//! What both sides of a git repository get when their states differ.
//!
//! Each name (a branch, a tag, a ref of a tool, the stash with its log) is compared
//! for itself with what both sides had last. A name that changed on one side only
//! takes that side, also a new one and one that was removed. Which file holds a name
//! says nothing: `git pack-refs` moves names and changes none.
//!
//! Where a work tree stands (its `HEAD`, its index, and an operation that is open) is
//! one thing, for the project and for each linked worktree. When only one side did
//! something there, that side goes on.
//!
//! A sync that both sides share says what changed. Where there is none, and no device of
//! Vapor sent the file, it can be a copy of long ago ([`Unsaid`]). Then this device keeps its
//! names, its `HEAD`, its index, and its open operation. Only a later commit of the same line
//! comes, and only where nothing is open or staged here.
//!
//! The rest is a [`Clash`], and the two states do not say it: one name with two new commits,
//! a work tree with work on both sides, two names that cannot stand next to each other,
//! and whatever cannot be read. No question asks the user yet (`choice` is for its answer). One case of two new commits is none: when one of them
//! is in the history of the other, that one lacks nothing.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use crate::repository_state::{
    Content, PACKED_REFS, Refs, Side, Which, comes_with_no_fetch, commits_of_a_reflog, folder_of,
    has_place, is_a_reflog, is_state, packed,
};

const HEAD: &str = "HEAD";
const INDEX: &str = "index";
const STASH: [&str; 2] = ["refs/stash", "logs/refs/stash"];
/// A tag stays where it is, so of two commits none is the later one.
const TAGS: &str = "refs/tags/";

/// The first commit that `is_it` says "yes" to, of a commit and those that it goes back
/// to.
pub type History<'a> = &'a dyn Fn(&str, &dyn Fn(&str) -> bool) -> Option<String>;

/// What both sides had last. The index of the sync has the hash of each file, and not its
/// content, but the file of a ref holds nothing but its commit.
pub struct Last<'a> {
    pub files: &'a BTreeMap<String, String>,
    pub hash_of: &'a dyn Fn(&[u8]) -> String,
}

/// Why the two states do not say what both sides get.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Clash {
    Unclear,
    Name(String),
    /// Two names, one of each side, that cannot stand next to each other: `a` and `a/b`.
    NoRoom(String, String),
    /// The work tree with this folder ([`Side::folders`]).
    WorkTree(String),
}

/// What both sides get.
#[derive(Clone, Debug)]
pub struct Merged {
    /// Each file of the state. One that is not in it, and that [`Self::removes`], goes.
    pub files: BTreeMap<String, Content>,
    pub refs: Refs,
    /// The side whose work tree goes on, and whether the other one had work in its own.
    pub work_tree: Which,
    pub other_had_work: bool,
    /// The commits of the cloud that need no ref: nobody has them, or a reflog of this
    /// device has them already.
    pub need_no_ref: BTreeSet<String>,
    /// The names of the cloud alone whose commit nobody has. They stay as they are, and do not
    /// come to this device.
    left: BTreeSet<String>,
    /// The refs that name another ref. They come and go like every other file.
    symbolic: BTreeSet<String>,
    is_a_choice: bool,
    /// The linked worktrees that both sides have.
    worktrees: BTreeSet<String>,
}

/// The two states, the ones of this device first.
pub struct Both<'a> {
    pub sides: [&'a Side; 2],
    pub refs: [Refs; 2],
    /// The hash of each file that says what was done.
    pub hashes: [BTreeMap<String, String>; 2],
    /// The folders ([`Side::folders`]) in which no operation is open and nothing is staged.
    pub quiet: [BTreeSet<String>; 2],
    pub unsaid: Unsaid,
    /// The side that the user chose.
    pub answer: Option<Which>,
    /// The remotes that the user has ([`crate::repository_state::remotes_in`]).
    pub remotes: BTreeSet<String>,
    /// The folders whose index has the same entries on both sides, with no operation open.
    pub same_index: BTreeSet<String>,
}

/// What nothing vouches for in the state of the cloud.
#[derive(Clone, Debug, Default)]
pub struct Unsaid {
    /// The files that never synced, and that no device of Vapor sent.
    pub files: BTreeSet<String>,
    /// The commits that only such files name, and whose object is nowhere.
    pub commits: BTreeSet<String>,
    /// This device sent the `HEAD` in the cloud. So it has the whole repository since then, and
    /// what it lacks is not on its way.
    pub is_next_to_ours: bool,
}

impl Unsaid {
    /// The refs of the state in the cloud. An old reflog of the stash next to a newer
    /// `refs/stash`, or next to none, names entries that are dropped since.
    pub fn refs_of(&self, there: &Side) -> io::Result<Refs> {
        let mut there = there.clone();
        let is_packed = !there.files.contains_key(STASH[0]) && self.files.contains(PACKED_REFS);
        let is_whole = is_packed || self.files.contains(STASH[0]);
        if self.files.contains(STASH[1]) && !is_whole {
            there.files.remove(STASH[1]);
        }
        Refs::of(&there)
    }
}

/// Where a work tree stands on one side.
struct Tree {
    head: String,
    branch: Option<String>,
    commit: Option<String>,
    /// The hash of its index. `None` too when the entries are the same on both sides.
    index: Option<String>,
    has_the_last_index: bool,
    /// Everything that was done there is in a commit.
    is_quiet: bool,
    /// Nothing was done there since the last sync.
    did_nothing: bool,
    /// Nothing vouches for it.
    is_unsaid: bool,
}

/// A name with its commit, and the side that it is taken from. `None` when both have it.
type Names = BTreeMap<String, (String, Option<Which>)>;

impl Both<'_> {
    /// What both sides get. With `choice`, the answer of the user, the work trees are the
    /// ones of that side, and so is each name over which the two clash.
    pub fn merged(
        &self,
        last: &Last<'_>,
        history: History<'_>,
        choice: Option<Which>,
    ) -> io::Result<Result<Merged, Clash>> {
        // Without its `HEAD` the cloud has a part of the repository, from a first sync or a
        // removal that did not come to its end. Nobody removed a name that is not in that part.
        let mut files = Cow::Borrowed(last.files);
        if self.lacks_its_head() {
            (files.to_mut()).retain(|name, _| self.sides[1].files.contains_key(name));
        }
        let hash_of = last.hash_of;
        let last = Last {
            files: &files,
            hash_of,
        };
        let last = Known::new(&last, self)?;
        self.merge(&last, history, choice)
    }

    /// Whether the cloud has a part of a repository only: `HEAD` goes up last.
    fn lacks_its_head(&self) -> bool {
        !self.sides[1].files.contains_key(HEAD)
    }

    fn merge(
        &self,
        last: &Known<'_>,
        history: History<'_>,
        choice: Option<Which>,
    ) -> io::Result<Result<Merged, Clash>> {
        // `HEAD` goes up last, so the cloud can lack it, and this device cannot.
        let has_a_head = self.sides[0].files.contains_key(HEAD);
        let is_unclear = !has_a_head || self.refs.iter().any(|refs| refs.is_unclear);
        if choice.is_none() && is_unclear {
            return Ok(Err(Clash::Unclear));
        }
        let symbolic = self.refs[0].symbolic.union(&self.refs[1].symbolic);
        let symbolic: BTreeSet<String> = symbolic.cloned().collect();
        for name in &symbolic {
            let texts = [self.sides[0].text(name)?, self.sides[1].text(name)?];
            if let ([Some(here), Some(there)], None) = (&texts, choice)
                && here.trim() != there.trim()
            {
                return Ok(Err(Clash::Unclear));
            }
        }
        let mut trees: [BTreeMap<String, Tree>; 2] = [BTreeMap::new(), BTreeMap::new()];
        for (at, side) in self.sides.iter().enumerate() {
            for folder in side.folders() {
                trees[at].insert(folder.to_string(), self.tree(last, at, folder)?);
            }
        }
        let mut need_no_ref = self.unsaid.commits.clone();
        let left = self.names_that_stay_there(last);
        let names = match self.names(last, history, &trees, choice, &mut need_no_ref, &left) {
            Ok(names) => names,
            Err(clash) => return Ok(Err(clash)),
        };
        let mut of_the_trees: BTreeMap<String, (Which, bool)> = BTreeMap::new();
        let folders: BTreeSet<&String> = trees[0].keys().chain(trees[1].keys()).collect();
        for folder in folders {
            let found = match [&trees[0], &trees[1]].map(|trees| trees.get(folder)) {
                [Some(here), Some(there)] if self.is_nowhere(there.commit.as_ref()) => {
                    is_at_its_commit(here, &names).then_some((Which::Here, !there.did_nothing))
                }
                [Some(here), Some(there)] => {
                    side_that_goes_on([here, there], &names, last, folder, history, choice)
                }
                // Without a `HEAD` on one side there is one work tree.
                [Some(_), None] if folder.is_empty() => Some((Which::Here, false)),
                [None, Some(_)] if folder.is_empty() => Some((Which::There, false)),
                // The data of a linked one comes and goes like every other file. Its index
                // is of one commit, so its branch has to be there.
                [Some(only), None] | [None, Some(only)] => {
                    let head = format!("{folder}{HEAD}");
                    let is_unsaid = self.unsaid.files.contains(&head);
                    // The other side removed it with its branch, and its data goes next.
                    let is_removed = last.files.contains_key(&head) && only.did_nothing;
                    if choice.is_none()
                        && !is_removed
                        && !is_at_its_commit(only, &names)
                        && !self.is_nowhere(only.commit.as_ref())
                        && !is_unsaid
                    {
                        return Ok(Err(Clash::WorkTree(folder.clone())));
                    }
                    continue;
                }
                [None, None] => continue,
            };
            let Some(found) = found else {
                return Ok(Err(Clash::WorkTree(folder.clone())));
            };
            of_the_trees.insert(folder.clone(), found);
        }
        let stash = match self.stash(last) {
            Some(side) => side,
            None => match choice {
                Some(side) => side,
                None => return Ok(Err(Clash::Name(STASH[0].to_string()))),
            },
        };
        let of_the_project = of_the_trees.get("").copied();
        let (work_tree, other_had_work) = of_the_project.unwrap_or((Which::There, false));
        let files = self.files(last, &names, &of_the_trees, work_tree, stash)?;
        let files = self.with_the_other_reflogs(last, files, &names, &left, stash);
        Ok(Ok(Merged {
            refs: self.refs_from_now_on(&names, &of_the_trees, stash),
            files,
            work_tree,
            other_had_work: other_had_work || of_the_trees.values().any(|(_, had)| *had),
            need_no_ref,
            symbolic,
            left,
            is_a_choice: choice.is_some(),
            worktrees: of_the_trees.into_keys().collect(),
        }))
    }

    fn is_nowhere(&self, commit: Option<&String>) -> bool {
        commit.is_some_and(|commit| self.unsaid.commits.contains(commit))
    }

    /// The names that only the cloud has, with a commit that nobody has. One that synced was
    /// removed here, and goes there too.
    fn names_that_stay_there(&self, last: &Known<'_>) -> BTreeSet<String> {
        let [here, there] = &self.refs;
        let names = there.commits.iter().filter(|(name, commit)| {
            self.is_nowhere(Some(commit))
                && !here.commits.contains_key(*name)
                && !last.had(name, Some(commit))
        });
        let has_a_stash = here.stash.is_empty()
            && self.has_a_stash_that_is_nowhere()
            && !self.has_the_last_stash(last, 1);
        let stash = has_a_stash.then(|| STASH[0].to_string());
        names.map(|(name, _)| name.clone()).chain(stash).collect()
    }

    fn has_a_stash_that_is_nowhere(&self) -> bool {
        (self.refs[1].stash.iter()).any(|commit| self.is_nowhere(Some(commit)))
    }

    fn has_the_last_stash(&self, last: &Known<'_>, at: usize) -> bool {
        let says_nothing =
            |name: &&&str| at == Which::There as usize && self.unsaid.files.contains(**name);
        let mut said = STASH.iter().filter(|name| !says_nothing(name));
        said.all(|name| match *name == STASH[0] {
            // git packs this one too, and the commit is the same.
            true => last.had(name, self.refs[at].stash.first()),
            false => last.is_the_file(name, self.hashes[at].get(*name)),
        })
    }

    fn tree(&self, last: &Known<'_>, at: usize, folder: &str) -> io::Result<Tree> {
        let name = format!("{folder}{HEAD}");
        let head = self.sides[at].text(&name)?.unwrap_or_default();
        let head = head.trim().to_string();
        let branch = head.strip_prefix("ref: ").map(str::to_string);
        let commit = match &branch {
            Some(branch) => self.refs[at].commits.get(branch).cloned(),
            None => Some(head.clone()),
        };
        let is_quiet = self.quiet[at].contains(folder);
        // What nothing vouches for is the work of nobody.
        let is_of_the_cloud = at == Which::There as usize;
        let is_unsaid = |name: &str| is_of_the_cloud && self.unsaid.files.contains(name);
        // The reflog can have the only name of a commit that a `git reset` dropped. One that
        // never synced says nothing.
        let log = format!("{folder}logs/{HEAD}");
        let is_as_last = last.is_the_file(&name, self.hashes[at].get(&name))
            && (!last.files.contains_key(&log)
                || last.is_the_file(&log, self.hashes[at].get(&log)))
            && (branch.as_ref()).is_none_or(|branch| {
                last.had(branch, commit.as_ref()) || is_of_the_cloud && self.is_unsaid(branch)
            });
        let index = format!("{folder}{INDEX}");
        let has_the_same = self.same_index.contains(folder);
        let is_no_work = is_quiet || has_the_same || is_unsaid(&index);
        Ok(Tree {
            is_unsaid: is_unsaid(&name),
            did_nothing: is_unsaid(&name) || is_no_work && is_as_last,
            head,
            branch,
            commit,
            has_the_last_index: last.files.contains_key(&index)
                && last.is_the_file(&index, self.hashes[at].get(&index)),
            index: match has_the_same {
                true => None,
                false => self.hashes[at].get(&index).cloned(),
            },
            is_quiet,
        })
    }

    fn names(
        &self,
        last: &Known<'_>,
        history: History<'_>,
        trees: &[BTreeMap<String, Tree>; 2],
        choice: Option<Which>,
        need_no_ref: &mut BTreeSet<String>,
        left: &BTreeSet<String>,
    ) -> Result<Names, Clash> {
        // The branch of a work tree that the user chose has to be at its commit.
        let checked_out: BTreeSet<&String> = match choice {
            Some(side) => (trees[side as usize].values())
                .filter_map(|tree| tree.branch.as_ref())
                .collect(),
            None => BTreeSet::new(),
        };
        let mut names = Names::new();
        let all: BTreeSet<&String> = (self.refs.iter())
            .flat_map(|refs| refs.commits.keys())
            .collect();
        for name in all {
            let commits = self.refs.each_ref().map(|refs| refs.commits.get(name));
            if commits[0] == commits[1] {
                names.extend(commits[0].map(|commit| (name.clone(), (commit.clone(), None))));
                continue;
            }
            if left.contains(name) {
                continue;
            }
            let said = match choice.filter(|_| checked_out.contains(name)) {
                _ if self.is_nowhere(commits[1]) => Some(Which::Here),
                Some(side) => Some(side),
                None if commits[1].is_some() && self.is_unsaid(name) => {
                    let (side, was_here) = self.side_in_doubt(name, commits, trees, history);
                    need_no_ref.extend(commits[1].filter(|_| was_here).cloned());
                    Some(side)
                }
                None => side_of(name, commits, last, history).or(choice),
            };
            // Without a `HEAD` there, the work tree of the later commit did not come. With the
            // index here, the next commit would take that one back.
            let comes_alone = said == Some(Which::There)
                && choice.is_none()
                && self.lacks_its_head()
                && (trees[0].values()).any(|tree| tree.branch.as_ref() == Some(name));
            let said = said.filter(|_| !comes_alone);
            let side = said.ok_or_else(|| Clash::Name(name.clone()))?;
            if let Some(commit) = commits[side as usize] {
                names.insert(name.clone(), (commit.clone(), Some(side)));
            }
        }
        while let Some((one, other)) = self.two_with_no_room(&names) {
            let is_in_doubt =
                |name: &&String| !self.refs[0].commits.contains_key(*name) && self.is_unsaid(name);
            if let Some(goes) = [&one, &other].into_iter().find(is_in_doubt) {
                names.remove(goes);
                continue;
            }
            let side = choice.ok_or_else(|| Clash::NoRoom(one.clone(), other.clone()))?;
            let of_the_side = &self.refs[side as usize].commits;
            let goes = match of_the_side.contains_key(&one) {
                true => other,
                false => one,
            };
            names.remove(&goes);
        }
        Ok(names)
    }

    /// Whether nothing vouches for the ref `name` in the cloud.
    fn is_unsaid(&self, name: &str) -> bool {
        let has_a_file = self.sides[1].files.contains_key(name);
        let file = if has_a_file { name } else { PACKED_REFS };
        self.unsaid.files.contains(file)
    }

    /// The side of the ref `name` when nothing vouches for the one in the cloud: this device,
    /// unless the commit there is a later one of the same line, and no work here is in the way.
    /// The second value says whether this device had the commit of the cloud before.
    fn side_in_doubt(
        &self,
        name: &str,
        commits: [Option<&String>; 2],
        trees: &[BTreeMap<String, Tree>; 2],
        history: History<'_>,
    ) -> (Which, bool) {
        let [Some(here), Some(there)] = commits else {
            // A name that this device lacks takes the place of none.
            let side = commits[0].map_or(Which::There, |_| Which::Here);
            return (side, false);
        };
        // A reflog comes down before its ref, so its last lines can be of a later commit there.
        let log = self.sides[0].text(&format!("logs/{name}"));
        let log = log.ok().flatten().unwrap_or_default();
        let mut until_now = commits_of_a_reflog(&log)
            .rev()
            .skip_while(|commit| *commit != here);
        let was_here = until_now.any(|commit| commit == there)
            || history(here, &|commit| commit == there).is_some();
        let is_later =
            !name.starts_with(TAGS) && history(there, &|commit| commit == here).is_some();
        if was_here || !is_later {
            return (Which::Here, was_here);
        }
        // A branch moves with its work tree: with nothing open or staged in it, and when the
        // cloud has the whole of it at that commit.
        let mut checked_out = trees[0]
            .iter()
            .filter(|(_, tree)| tree.branch.as_deref() == Some(name));
        let may_move = checked_out.all(|(folder, tree)| {
            let is_unsaid = |part: &str| self.unsaid.files.contains(&format!("{folder}{part}"));
            tree.is_quiet
                && trees[1]
                    .get(folder)
                    .is_some_and(|there| there.head == tree.head)
                && [HEAD, INDEX].into_iter().all(is_unsaid)
        });
        match may_move {
            true => (Which::There, false),
            false => (Which::Here, false),
        }
    }

    /// The side of which the reflog `name` stays, when the ref is the one of the side `from`.
    /// One that begins with all lines of the other one is the newer one.
    fn side_of_a_log(
        &self,
        last: &Known<'_>,
        name: &str,
        from: Option<Which>,
    ) -> io::Result<Which> {
        let is_old = self.unsaid.files.contains(name) && from != Some(Which::There);
        let (here, there) = match [0, 1].map(|at: usize| self.sides[at].text(name)) {
            [Ok(Some(here)), Ok(Some(there))] => (here, there),
            [here, there] => {
                return Ok(match (here?.is_some(), there?.is_some()) {
                    // An old one is no reflog of the ref that is here.
                    (false, true) if !is_old => Which::There,
                    _ => Which::Here,
                });
            }
        };
        let begins_with = |one: &str, other: &str| !other.is_empty() && one.starts_with(other);
        let is_as_last = |side: usize| last.is_the_file(name, self.hashes[side].get(name));
        let in_doubt = self.answer.unwrap_or(Which::Here);
        Ok(match () {
            () if here == there || is_as_last(0) && !begins_with(&here, &there) => Which::There,
            () if is_as_last(1) || begins_with(&here, &there) => Which::Here,
            () if begins_with(&there, &here) => Which::There,
            // Both wrote more since they were the same, or the user said which one goes on.
            () if last.files.contains_key(name) || self.answer.is_some() => {
                from.unwrap_or(in_doubt)
            }
            () => in_doubt,
        })
    }

    /// Two names that cannot stand next to each other: in git a ref `a` and a ref `a/b`
    /// cannot both be, and two names with other capitals are one file on most Macs. Two
    /// that one side has already can.
    fn two_with_no_room(&self, names: &Names) -> Option<(String, String)> {
        let mut full: BTreeMap<String, &String> = BTreeMap::new();
        let has_both = |one: &String, other: &String| {
            let has = |refs: &Refs| {
                [one, other]
                    .iter()
                    .all(|name| refs.commits.contains_key(*name))
            };
            self.refs.iter().any(has)
        };
        for name in names.keys() {
            if let Some(other) = full.insert(name.to_lowercase(), name)
                && !has_both(name, other)
            {
                return Some((name.clone(), other.clone()));
            }
        }
        for (lower, name) in &full {
            for (at, _) in lower.match_indices('/') {
                if let Some(other) = full.get(&lower[..at])
                    && !has_both(name, other)
                {
                    return Some(((*name).clone(), (*other).clone()));
                }
            }
        }
        None
    }

    fn stash(&self, last: &Known<'_>) -> Option<Which> {
        if self.refs[0].stash == self.refs[1].stash {
            let log = STASH[1];
            let has_no_log = !self.sides[1].files.contains_key(log);
            return Some(match has_no_log || self.unsaid.files.contains(log) {
                true => Which::Here,
                false => Which::There,
            });
        }
        if self.has_a_stash_that_is_nowhere() {
            return Some(Which::Here);
        }
        // The rest of the list has still to go up.
        let is_in_the_one_here = |commit| self.refs[0].stash.contains(commit);
        if self.lacks_its_head() && self.refs[1].stash.iter().all(is_in_the_one_here) {
            return Some(Which::Here);
        }
        let is_as_last = |at: usize| self.has_the_last_stash(last, at);
        // The newest entry is the first one, so a longer stash ends with the shorter one.
        let has_all = |one: usize, other: usize| {
            self.refs[one].stash.ends_with(&self.refs[other].stash) && !is_as_last(one)
        };
        match () {
            () if is_as_last(0) => Some(Which::There),
            () if is_as_last(1) => Some(Which::Here),
            () if has_all(0, 1) => Some(Which::Here),
            () if has_all(1, 0) => Some(Which::There),
            () if self.is_unsaid(STASH[0]) => Some(Which::Here),
            () => None,
        }
    }

    fn files(
        &self,
        last: &Known<'_>,
        names: &Names,
        trees: &BTreeMap<String, (Which, bool)>,
        work_tree: Which,
        stash: Which,
    ) -> io::Result<BTreeMap<String, Content>> {
        let mut files = BTreeMap::new();
        let of = |side: Which, name: &str| {
            let path = self.sides[side as usize].files.get(name)?;
            Some((name.to_string(), Content::Of(path.clone())))
        };
        // With no `HEAD` the folder is no repository for git, and with no index each file of its
        // commit counts as a removed one. A new repository in the place of the old one has no
        // commit yet, and the old index names objects that go.
        files.extend(of(work_tree.other(), HEAD));
        if (self.refs[work_tree as usize].head_of(self.sides[work_tree as usize], ""))?.is_some() {
            files.extend(of(work_tree.other(), INDEX));
        }
        for (folder, (side, _)) in trees {
            let side = *side;
            let names = self.sides[side as usize].files.keys();
            let own = names.filter(|name| folder_of(name) == *folder && !is_of_a_ref(name));
            files.extend(own.filter_map(|name| of(side, name)));
            // With both at one commit, the reflog has nothing to follow.
            let at = |side: usize| self.refs[side].head_of(self.sides[side], folder);
            let moved = at(0)? != at(1)?;
            let log = format!("{folder}logs/{HEAD}");
            files.extend(of(
                self.side_of_a_log(last, &log, moved.then_some(side))?,
                &log,
            ));
        }
        // The names that git packed, less the ones that go. The side that packed them since
        // the last sync has the newer form.
        let hash_on = |side: Which| self.hashes[side as usize].get(PACKED_REFS);
        let packed_now = |side: &Which| !last.is_the_file(PACKED_REFS, hash_on(*side));
        let mut sides = [work_tree, work_tree.other()];
        if packed_now(&sides[1]) && !packed_now(&sides[0]) {
            sides.reverse();
        }
        let has_a_pack =
            |side: &&Which| self.sides[**side as usize].files.contains_key(PACKED_REFS);
        let mut in_the_pack = BTreeMap::new();
        if let Some(side) = sides.iter().find(has_a_pack) {
            let text = self.sides[*side as usize]
                .text(PACKED_REFS)?
                .unwrap_or_default();
            let has_a_stash = !self.refs[stash as usize].stash.is_empty();
            let stays = |name: &str| match name == STASH[0] {
                true => has_a_stash,
                false => !is_state(name) || names.contains_key(name),
            };
            for (name, commit) in packed(&text).filter(|(name, _)| stays(name)) {
                in_the_pack.insert(name.to_string(), commit.to_string());
            }
            // A ref that keeps a commit can be in the pack of the other side alone.
            let other = self.sides[side.other() as usize].text(PACKED_REFS)?;
            let other = other.unwrap_or_default();
            let more = packed(&other).filter(|(name, _)| {
                comes_with_no_fetch(name, &self.remotes) && !in_the_pack.contains_key(*name)
            });
            let more: BTreeMap<&str, &str> = more.collect();
            let is_whole = packed(&text).all(|(name, _)| stays(name)) && more.is_empty();
            files.extend(match is_whole {
                true => of(*side, PACKED_REFS),
                false => Some((
                    PACKED_REFS.to_string(),
                    Content::Text(with(&without(&text, &stays), &more)),
                )),
            });
        }
        let has_it = |side: Which, name: &str, commit: &str| -> io::Result<bool> {
            let text = self.sides[side as usize].text(name)?;
            Ok(text.is_some_and(|text| text.trim() == commit))
        };
        for (name, (commit, from)) in names {
            let from_first = from.unwrap_or(Which::There);
            let mut file = None;
            for side in [from_first, from_first.other()] {
                if file.is_none() && has_it(side, name, commit)? {
                    file = of(side, name);
                }
            }
            if file.is_none() && in_the_pack.get(name) != Some(commit) {
                file = Some((name.clone(), Content::Commit(commit.clone())));
            }
            files.extend(file);
            let log = format!("logs/{name}");
            files.extend(of(self.side_of_a_log(last, &log, *from)?, &log));
        }
        if let Some(newest) = self.refs[stash as usize].stash.first() {
            files.extend(of(stash, STASH[1]));
            let file = of(stash, STASH[0]);
            files.extend(file.or_else(|| {
                let is_packed = in_the_pack.get(STASH[0]) == Some(newest);
                (!is_packed).then(|| (STASH[0].to_string(), Content::Commit(newest.clone())))
            }));
        }
        Ok(files)
    }

    /// The files with each reflog that nothing says goes. One goes with its ref, when that was there
    /// at the last sync. Next to a repository that this device sent, one that only the cloud has
    /// is of long ago when its branch is at another commit here or nowhere. Each other one stays
    /// or comes, when it has room: on a new device its ref can still be on its way.
    fn with_the_other_reflogs(
        &self,
        last: &Known<'_>,
        mut files: BTreeMap<String, Content>,
        names: &Names,
        left: &BTreeSet<String>,
        stash: Which,
    ) -> BTreeMap<String, Content> {
        let has_a_stash = !self.refs[stash as usize].stash.is_empty();
        let is_symbolic = |of: &str| self.refs.iter().any(|refs| refs.symbolic.contains(of));
        let has_its_ref =
            |of: &str| names.contains_key(of) || is_symbolic(of) || of == STASH[0] && has_a_stash;
        let is_of_long_ago = |of: &str| {
            let moved = matches!(names.get(of), Some((_, Some(Which::Here))));
            self.unsaid.is_next_to_ours && (moved || !has_its_ref(of))
        };
        for (side, state) in [Which::Here, Which::There].into_iter().zip(self.sides) {
            for (log, path) in state.files.iter().filter(|(name, _)| is_a_reflog(name)) {
                let of = log.strip_prefix("logs/").unwrap_or_default();
                let is_of_a_ref = of.starts_with("refs/");
                let goes = is_of_a_ref
                    && (last.has(of) && !has_its_ref(of)
                        || side == Which::There && is_of_long_ago(of));
                if files.contains_key(log) || left.contains(of) || goes {
                    continue;
                }
                let others = files.keys().chain(self.sides[0].files.keys());
                if side == Which::Here || has_place(log, others) {
                    files.insert(log.clone(), Content::Of(path.clone()));
                }
            }
        }
        files
    }

    fn refs_from_now_on(
        &self,
        names: &Names,
        trees: &BTreeMap<String, (Which, bool)>,
        stash: Which,
    ) -> Refs {
        let mut refs = Refs::default();
        let commits = names
            .iter()
            .map(|(name, (commit, _))| (name.clone(), commit.clone()));
        refs.commits = commits.collect();
        refs.stash.clone_from(&self.refs[stash as usize].stash);
        for (at, side) in [Which::Here, Which::There].into_iter().enumerate() {
            for (head, commit) in &self.refs[at].detached {
                let stays = trees
                    .get(folder_of(head))
                    .is_none_or(|(from, _)| *from == side);
                if stays && !self.is_nowhere(Some(commit)) {
                    refs.detached.insert(head.clone(), commit.clone());
                }
            }
        }
        refs
    }
}

impl Merged {
    /// Whether the file `name` goes when [`Self::files`] does not have it. What the user
    /// did not choose goes whole. Else only a ref and its reflog do: any other file that one
    /// side alone has says nothing about a name or a work tree. The data of a linked worktree
    /// that one side alone has comes and goes like every file.
    pub fn removes(&self, name: &str) -> bool {
        let of = name.strip_prefix("logs/").unwrap_or(name);
        (is_of_a_ref(name) && !self.leaves_alone(name) && !self.symbolic.contains(of))
            || self.is_a_choice && self.worktrees.contains(folder_of(name))
    }

    /// Whether the ref `name`, or the ref of the reflog `name`, stays in the cloud and does not
    /// come here.
    pub fn leaves_alone(&self, name: &str) -> bool {
        self.left
            .contains(name.strip_prefix("logs/").unwrap_or(name))
    }
}

/// Whether the file `name` is a ref, the file of many, or the reflog of one.
fn is_of_a_ref(name: &str) -> bool {
    let folders = ["refs/", "logs/refs/"];
    name == PACKED_REFS || folders.iter().any(|folder| name.starts_with(folder))
}

/// The side whose commit the ref `name` gets. `None` for a clash.
fn side_of(
    name: &str,
    commits: [Option<&String>; 2],
    last: &Known<'_>,
    history: History<'_>,
) -> Option<Which> {
    if last.had(name, commits[0]) {
        return Some(Which::There);
    }
    if last.had(name, commits[1]) {
        return Some(Which::Here);
    }
    // One side removed what the other one changed, or both changed it.
    let [Some(here), Some(there)] = commits else {
        return None;
    };
    if name.starts_with(TAGS) {
        return None;
    }
    for (behind, further, side) in [(here, there, Which::There), (there, here, Which::Here)] {
        if history(further, &|commit| commit == behind).is_none() {
            continue;
        }
        // Both came after the commit that both had last. Else one side went back, as with a
        // `git reset`, and that is a change too.
        let is_new = last.had(name, None);
        let is_after = is_new
            || history(behind, &|commit| last.had(name, Some(&commit.to_string()))).is_some();
        return is_after.then_some(side);
    }
    None
}

/// An index is of one commit. With its branch at another one, the next commit of the user
/// would take back what lies between the two.
fn is_at_its_commit(tree: &Tree, names: &Names) -> bool {
    (tree.branch.as_ref())
        .is_none_or(|branch| names.get(branch).map(|(commit, _)| commit) == tree.commit.as_ref())
}

/// The side whose work tree goes on, and whether the other one had work in its own. `None`
/// for a clash.
fn side_that_goes_on(
    trees: [&Tree; 2],
    names: &Names,
    last: &Known<'_>,
    folder: &str,
    history: History<'_>,
    choice: Option<Which>,
) -> Option<(Which, bool)> {
    if let Some(side) = choice {
        return Some((side, !trees[side.other() as usize].did_nothing));
    }
    // To take a file out of the index again, or a `git reset --hard`, leaves no other sign.
    let mut both = [Which::There, Which::Here];
    if trees[1].has_the_last_index && !trees[0].has_the_last_index {
        both.reverse();
    }
    let goes_on = both.map(|side| (side, trees[side as usize], trees[side.other() as usize]));
    let goes_on = goes_on
        .into_iter()
        .filter(|(_, tree, _)| is_at_its_commit(tree, names));
    let mut goes_on = goes_on.collect::<Vec<_>>().into_iter();
    let stands = |tree: &Tree| (tree.head.clone(), tree.index.clone(), tree.is_quiet);
    if let Some((side, tree, other)) = goes_on.clone().find(|(_, _, other)| other.did_nothing) {
        // Somebody can still miss what nothing vouches for.
        return Some((side, other.is_unsaid && stands(tree) != stands(other)));
    }
    if stands(trees[0]) == stands(trees[1]) && goes_on.len() == 2 {
        return Some((Which::There, false));
    }
    // Both did something. One has all of the other one when that is in commits, and these
    // are in the history of its own: after a `git merge`, and for an old copy that Vapor
    // sees for the first time. With two branches the user moved one of the two.
    let was_never_seen = !last.files.contains_key(&format!("{folder}{HEAD}"));
    goes_on
        .find(|(_, tree, other)| {
            let is_in_it = match (&other.commit, &tree.commit) {
                (Some(commit), Some(from)) => history(from, &|found| found == commit).is_some(),
                (None, _) => true,
                (Some(_), None) => false,
            };
            other.is_quiet && is_in_it && (tree.head == other.head || was_never_seen)
        })
        .map(|(side, ..)| (side, true))
}

/// [`Last`], with the names that were in `packed-refs`.
struct Known<'a> {
    files: &'a BTreeMap<String, String>,
    hash_of: &'a dyn Fn(&[u8]) -> String,
    /// `None` when no side has that file as it was.
    packed: Option<BTreeMap<String, String>>,
}

impl<'a> Known<'a> {
    fn new(last: &Last<'a>, both: &Both<'_>) -> io::Result<Self> {
        let mut packed_names = None;
        match last.files.get(PACKED_REFS) {
            None => packed_names = Some(BTreeMap::new()),
            Some(hash) => {
                for (side, hashes) in both.sides.iter().zip(&both.hashes) {
                    if hashes.get(PACKED_REFS) == Some(hash) {
                        let text = side.text(PACKED_REFS)?.unwrap_or_default();
                        let names = packed(&text);
                        let names =
                            names.map(|(name, commit)| (name.to_string(), commit.to_string()));
                        packed_names = Some(names.collect());
                    }
                }
            }
        }
        Ok(Self {
            files: last.files,
            hash_of: last.hash_of,
            packed: packed_names,
        })
    }

    /// Whether the ref `name` had this commit last, and with `None`, whether it was not
    /// there. What nothing says is a "no".
    fn had(&self, name: &str, commit: Option<&String>) -> bool {
        match (self.files.get(name), commit) {
            (Some(hash), Some(commit)) => (self.hash_of)(format!("{commit}\n").as_bytes()) == *hash,
            (Some(_), None) => false,
            (None, commit) => {
                (self.packed.as_ref()).is_some_and(|packed| packed.get(name) == commit)
            }
        }
    }

    /// Whether the ref `name` was there.
    fn has(&self, name: &str) -> bool {
        let is_packed = |packed: &BTreeMap<String, String>| packed.contains_key(name);
        self.files.contains_key(name) || self.packed.as_ref().is_some_and(is_packed)
    }

    /// Whether the file `name` is the one of the last sync, or was not there then too.
    fn is_the_file(&self, name: &str, hash: Option<&String>) -> bool {
        self.files.get(name) == hash
    }
}

/// The text of a `packed-refs` with these names too. git looks a name up in the sorted lines.
fn with(text: &str, more: &BTreeMap<&str, &str>) -> String {
    if more.is_empty() {
        return text.to_string();
    }
    let mut head = String::new();
    let mut of_each: BTreeMap<String, String> = BTreeMap::new();
    let mut at = String::new();
    for line in text.split_inclusive('\n') {
        if line.starts_with('#') {
            head += line;
            continue;
        }
        if let Some((name, _)) = packed(line).next() {
            at = name.to_string();
        }
        *of_each.entry(at.clone()).or_default() += line;
    }
    for (name, commit) in more {
        of_each.insert((*name).to_string(), format!("{commit} {name}\n"));
    }
    head + &of_each.into_values().collect::<String>()
}

/// The text of a `packed-refs` without the names that do not stay. A line that begins with
/// `^` belongs to the one before it.
fn without(text: &str, stays: &dyn Fn(&str) -> bool) -> String {
    let mut goes = false;
    let lines = text.split_inclusive('\n').filter(|line| {
        if !line.starts_with('^') {
            goes = !line.starts_with('#') && packed(line).any(|(name, _)| !stays(name));
        }
        !goes
    });
    lines.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository_state::kept_after;
    use crate::repository_state::tests::{id, reflog, side};
    use crate::repository_state::{Which::Here, Which::There};
    use std::path::Path;

    /// `2` comes after `1`, `3` after `2`, and so on. A letter comes after nothing.
    fn history(from: &str, is_it: &dyn Fn(&str) -> bool) -> Option<String> {
        let first = from.chars().next().expect("an id");
        let older = first
            .to_digit(10)
            .into_iter()
            .flat_map(|last| (1..last).rev());
        let older = older.map(|digit| id(char::from_digit(digit, 10).expect("a digit")));
        std::iter::once(from.to_string())
            .chain(older)
            .find(|commit| is_it(commit))
    }

    /// The hash of a file is its content here.
    fn hashes(side: &Side) -> BTreeMap<String, String> {
        let text = |name: &String| side.text(name).expect("a file").expect("a text");
        let names = side.files.keys().map(|name| (name.clone(), text(name)));
        names.collect()
    }

    /// A state with `main` checked out. Each entry is a file with its text, or `name=commit`
    /// for a branch. An index says of which commit it is, and `+` that more is staged.
    fn state(folder: &Path, entries: &str) -> Side {
        let mut files = vec![("HEAD".to_string(), "ref: refs/heads/main\n".to_string())];
        let mut packed = String::new();
        for entry in entries.split_whitespace() {
            let (name, value) = entry.split_once('=').expect("a name and a value");
            let commit = || id(value.chars().next().expect("a commit"));
            match name {
                "on" => files[0].1 = format!("ref: refs/heads/{value}\n"),
                "at" => files[0].1 = commit() + "\n",
                "index" => files.push((name.to_string(), format!("index of {value}"))),
                "stash" => {
                    files.push(("refs/stash".to_string(), commit() + "\n"));
                    let log: String = value.chars().rev().collect();
                    files.push(("logs/refs/stash".to_string(), reflog(&log)));
                }
                "stash-log" => files.push((STASH[1].to_string(), reflog(value))),
                "packed-stash" => {
                    packed += &format!("{} refs/stash\n", commit());
                    files.push((STASH[1].to_string(), reflog(value)));
                }
                name if name.starts_with("tag:") => {
                    let name = format!("refs/tags/{}", &name["tag:".len()..]);
                    files.push((name, commit() + "\n"));
                }
                name if name.starts_with("names:") => {
                    let name = format!("refs/heads/{}", &name["names:".len()..]);
                    files.push((name, format!("ref: refs/heads/{value}\n")));
                }
                "log" => files.push(("logs/HEAD".to_string(), reflog(value))),
                name if name.starts_with("log:") => {
                    let name = format!("logs/refs/heads/{}", &name["log:".len()..]);
                    files.push((name, reflog(value)));
                }
                name if name.starts_with("packed:") => {
                    packed += &format!("{} refs/heads/{}\n", commit(), &name["packed:".len()..]);
                }
                name if name.starts_with("worktrees/") => files.push((name.to_string(), commit())),
                name => files.push((format!("refs/heads/{name}"), commit() + "\n")),
            }
        }
        if !packed.is_empty() {
            files.push((
                "packed-refs".to_string(),
                format!("# pack-refs with: peeled \n{packed}"),
            ));
        }
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        side(folder, &files)
    }

    struct Case {
        temp: tempfile::TempDir,
        last: Option<Side>,
        sides: [Side; 2],
        unsaid: Unsaid,
        same_index: BTreeSet<String>,
    }

    impl Case {
        fn new(last: Option<&str>, here: &str, there: &str) -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let at = |name: &str, entries: &str| state(&temp.path().join(name), entries);
            let last = last.map(|last| at("last", last));
            let sides = [at("here", here), at("there", there)];
            Self::of(temp, last, sides)
        }

        /// A case of states that are on the disk. It writes into `temp` alone.
        fn of(temp: tempfile::TempDir, last: Option<Side>, sides: [Side; 2]) -> Self {
            Self {
                last,
                sides,
                unsaid: Unsaid::default(),
                same_index: BTreeSet::new(),
                temp,
            }
        }

        fn both(&self) -> Both<'_> {
            let [here, there] = &self.sides;
            let refs = [Refs::of(here), self.unsaid.refs_of(there)];
            let refs = refs.map(|refs| refs.expect("refs"));
            let quiet = |at: usize| -> BTreeSet<String> {
                let side = &self.sides[at];
                let is_quiet = |folder: &&str| {
                    let name = format!("{folder}index");
                    let index = side.text(&name).expect("a look");
                    let last = self.last.as_ref();
                    let last = last.and_then(|last| last.text(&name).expect("a look"));
                    let is_as_last = index.is_some() && index == last;
                    is_as_last || !index.is_some_and(|index| index.contains('+'))
                };
                side.folders()
                    .filter(is_quiet)
                    .map(str::to_string)
                    .collect()
            };
            Both {
                sides: self.sides.each_ref(),
                quiet: [quiet(0), quiet(1)],
                hashes: self.sides.each_ref().map(hashes),
                refs,
                unsaid: self.unsaid.clone(),
                answer: None,
                remotes: BTreeSet::from(["origin".to_string()]),
                same_index: self.same_index.clone(),
            }
        }

        fn merged(&self, choice: Option<Which>) -> Result<Merged, Clash> {
            self.merged_of(&mut self.both(), choice)
        }

        fn merged_of(&self, both: &mut Both<'_>, choice: Option<Which>) -> Result<Merged, Clash> {
            let files = self.last.as_ref().map(hashes).unwrap_or_default();
            let last = Last {
                files: &files,
                hash_of: &|bytes| String::from_utf8_lossy(bytes).into_owned(),
            };
            both.answer = choice;
            let merged = both.merged(&last, &history, choice);
            merged.expect("a merge")
        }

        /// The names that both sides get, each with the first letter of its commit, and the
        /// side whose work tree goes on.
        fn gets(&self, choice: Option<Which>) -> Result<(String, Which), Clash> {
            self.gets_of(&mut self.both(), choice)
        }

        fn gets_of(
            &self,
            both: &mut Both<'_>,
            choice: Option<Which>,
        ) -> Result<(String, Which), Clash> {
            let merged = self.merged_of(both, choice)?;
            let after = self.temp.path().join(format!("after-{choice:?}"));
            for (name, content) in &merged.files {
                let text = match content {
                    Content::Of(path) => std::fs::read_to_string(path).expect("a text"),
                    Content::Commit(commit) => commit.clone(),
                    Content::Text(text) => text.clone(),
                };
                let path = after.join(name);
                std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
                std::fs::write(path, text).expect("write");
            }
            let written = Side::here(&after).expect("the state");
            let refs = Refs::of(&written).expect("refs");
            assert_eq!(refs.commits, merged.refs.commits, "the files say the same");
            assert_eq!(refs.stash, merged.refs.stash);
            // The index is of the commit that its branch is at.
            let index = written.text("index").expect("a look").unwrap_or_default();
            let head = refs.head_of(&written, "").expect("a look");
            if let Some(of) = index.strip_prefix("index of ") {
                assert_eq!(of.chars().next(), head.and_then(|head| head.chars().next()));
            }
            // No commit is without a name.
            for refs in &both.refs {
                let kept = kept_after("device", refs, &merged.refs, led_to);
                for commit in refs.all() {
                    let is_led_to = merged
                        .refs
                        .all()
                        .any(|from| history(from, &|found| found == commit).is_some());
                    let has_a_name = is_led_to || kept.values().any(|kept| kept == commit);
                    assert!(has_a_name, "{} has no name", &commit[..1]);
                }
            }
            let names = merged.refs.commits.iter();
            let names = names.map(|(name, commit)| {
                format!(
                    "{}={}",
                    name.trim_start_matches("refs/heads/"),
                    &commit[..1]
                )
            });
            let mut names: Vec<String> = names.collect();
            if let Some(newest) = merged.refs.stash.first() {
                names.push(format!("stash={}", &newest[..1]));
            }
            Ok((names.join(" "), merged.work_tree))
        }
    }

    const STATES: [&str; 8] = [
        "main=1 index=1",
        "main=2 x=a index=2",
        "main=2 x=3 on=x index=3",
        "main=b x/y=a at=c index=c",
        "packed:main=1 packed:x=a index=1",
        "packed:main=1 main=3 stash=ba index=3+",
        "main=1 X=b stash=a index=1",
        "x=a at=a index=a",
    ];

    fn name_clash<T>(name: &str) -> Result<T, Clash> {
        Err(Clash::Name(format!("refs/{name}")))
    }

    fn no_room<T>(one: &str, other: &str) -> Result<T, Clash> {
        let [one, other] = [one, other].map(|name| format!("refs/heads/{name}"));
        Err(Clash::NoRoom(one, other))
    }

    /// A wait for the state holds the files here that would end it. So with any part of its own
    /// state in the cloud, as while a first sync is on its way, a device never waits for more:
    /// each file goes up. `HEAD` goes last.
    #[test]
    fn no_part_of_its_own_state_holds_a_device() {
        for (state, did_sync) in STATES
            .iter()
            .flat_map(|state| [(state, false), (state, true)])
        {
            let mut case = Case::new(did_sync.then_some(state), state, state);
            let whole = case.sides[1].files.clone();
            let wanted = case.both().refs[0].clone();
            for part in 0..1_u32 << whole.len() {
                let files = whole.iter().enumerate();
                let files = files.filter(|(at, (name, _))| part & 1 << at != 0 && *name != HEAD);
                let files = files.map(|(_, (name, path))| (name.clone(), path.clone()));
                case.sides[1].files = files.collect();
                let there: Vec<&String> = case.sides[1].files.keys().collect();
                let what = format!("{state}, synced: {did_sync}, there: {there:?}");
                let merged = case.merged(None).expect(&what);
                assert_eq!(merged.refs.commits, wanted.commits, "{what}");
                assert_eq!(merged.refs.stash, wanted.stash, "{what}");
                assert_eq!(merged.refs.detached, wanted.detached, "{what}");
                for name in whole.keys() {
                    assert!(merged.files.contains_key(name), "{what}: {name}");
                }
            }
        }
    }

    /// Somebody removes a project here and makes a new one in its place, with no commit yet. The
    /// index of the old one does not come back: its objects go.
    #[test]
    fn a_new_repository_does_not_get_the_index_of_the_old_one() {
        for (here, has_an_index) in [("x=1", false), ("main=1", true)] {
            let case = Case::new(Some("main=1 index=1"), here, "main=1 index=1");
            let merged = case.merged(None).expect("no clash");
            assert_eq!(merged.files.contains_key(INDEX), has_an_index, "{here}");
            assert_eq!(
                merged.refs.commits.contains_key("refs/heads/main"),
                has_an_index
            );
        }
    }

    /// Somebody removes a linked worktree and its branch on one side, and commits on `main` on
    /// the other one. The data of the worktree goes after the decision, so it does not hold it.
    #[test]
    fn a_linked_worktree_that_goes_with_its_branch_holds_nothing() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let at = |name: &str, commit: char, has_it: bool| {
            let mut files = vec![
                ("HEAD", "ref: refs/heads/main\n".to_string()),
                ("refs/heads/main", id(commit) + "\n"),
                ("index", format!("index of {commit}")),
            ];
            if has_it {
                files.extend([
                    ("refs/heads/x", id('1') + "\n"),
                    ("worktrees/w/HEAD", "ref: refs/heads/x\n".to_string()),
                    ("worktrees/w/index", "index of 1".to_string()),
                ]);
            }
            let files: Vec<(&str, &str)> = files
                .iter()
                .map(|(name, text)| (*name, text.as_str()))
                .collect();
            side(&temp.path().join(name), &files)
        };
        for (gone_here, gets) in [(true, There), (false, Here)] {
            let mut case = Case::new(None, "main=1", "main=1");
            let name = |side: &str| format!("{side}-{gone_here}");
            case.last = Some(at(&name("last"), '1', true));
            let commits = if gone_here { ['1', '2'] } else { ['2', '1'] };
            case.sides = [
                at(&name("here"), commits[0], !gone_here),
                at(&name("there"), commits[1], gone_here),
            ];
            let merged = case.merged(None).expect("no clash");
            assert_eq!(merged.work_tree, gets);
            let names: Vec<&String> = merged.refs.commits.keys().collect();
            assert_eq!(names, ["refs/heads/main"], "gone here: {gone_here}");
            assert!(!merged.files.contains_key("worktrees/w/HEAD"));
        }
    }

    /// The branch that is checked out here has a later commit in the cloud, and the index of that
    /// one did not come. The next commit of the user would take it back. Another branch comes.
    #[test]
    fn a_later_commit_without_its_work_tree_moves_no_branch_that_is_checked_out() {
        for (here, there, gets) in [
            ("main=1 index=1", "main=2", name_clash("heads/main")),
            ("main=1 x=1 index=1", "main=1 x=2", Ok("main=1 x=2")),
            ("main=2 index=2", "main=1", Ok("main=2")),
        ] {
            let mut case = Case::new(None, here, there);
            case.sides[1].files.remove(HEAD);
            let gets = gets.map(|names| (names.to_string(), Here));
            assert_eq!(case.gets(None), gets, "{here} against {there}");
        }
    }

    #[test]
    fn a_name_that_one_side_changed_takes_that_side() {
        for (what, last, here, there, gets) in [
            (
                "a commit there",
                "main=1 index=1",
                "main=1 index=1",
                "main=2 index=2",
                Ok(("main=2", There)),
            ),
            (
                "a commit here",
                "main=1 index=1",
                "main=2 index=2",
                "main=1 index=1",
                Ok(("main=2", Here)),
            ),
            (
                "a reset there",
                "main=3 index=3",
                "main=3 index=3",
                "main=1 index=1",
                Ok(("main=1", There)),
            ),
            (
                "an amend here",
                "main=a index=a",
                "main=b index=b",
                "main=a index=a",
                Ok(("main=b", Here)),
            ),
            (
                "a new branch here and a commit there",
                "main=1 index=1",
                "main=1 new=a index=1",
                "main=2 index=2",
                Ok(("main=2 new=a", There)),
            ),
            (
                "a branch that is removed here",
                "main=1 old=1 index=1",
                "main=1 index=1",
                "main=2 old=1 index=2",
                Ok(("main=2", There)),
            ),
            (
                "a branch that is removed there",
                "main=1 old=1 index=1",
                "main=2 old=1 index=2",
                "main=1 index=1",
                Ok(("main=2", Here)),
            ),
            (
                "removed here and moved there",
                "main=1 old=1 index=1",
                "main=1 index=1",
                "main=1 old=2 index=1",
                name_clash("heads/old"),
            ),
            (
                "two new commits",
                "main=1 index=1",
                "main=a index=a",
                "main=b index=b",
                name_clash("heads/main"),
            ),
            (
                "a merge here has the commit there",
                "main=1 index=1",
                "main=3 index=3",
                "main=2 index=2",
                Ok(("main=3", Here)),
            ),
            (
                "another history on both",
                "main=a index=a",
                "main=3 index=3",
                "main=2 index=2",
                name_clash("heads/main"),
            ),
            (
                "a reset there and a commit here",
                "main=2 index=2",
                "main=3 index=3",
                "main=1 index=1",
                name_clash("heads/main"),
            ),
            (
                "two that cannot stand next to each other",
                "main=1 index=1",
                "main=1 new=a index=1",
                "main=1 new/x=b index=1",
                no_room("new/x", "new"),
            ),
            (
                "the same in capitals",
                "main=1 index=1",
                "main=1 new=a index=1",
                "main=1 New=b index=1",
                no_room("new", "New"),
            ),
            (
                "a stash here",
                "main=1 index=1",
                "main=1 stash=a index=1",
                "main=2 index=2",
                Ok(("main=2 stash=a", There)),
            ),
            (
                "a stash that is dropped there",
                "main=1 stash=a index=1",
                "main=2 stash=a index=2",
                "main=1 index=1",
                Ok(("main=2", Here)),
            ),
            (
                "a stash that git packed here, and that is dropped there",
                "main=1 stash=a index=1",
                "main=1 packed-stash=a index=1",
                "main=1 index=1",
                Ok(("main=1", There)),
            ),
            (
                "one new tag on two commits",
                "main=1 index=1",
                "main=1 tag:v1=1 index=1",
                "main=1 tag:v1=2 index=1",
                name_clash("tags/v1"),
            ),
            (
                "a stash on each",
                "main=1 index=1",
                "main=1 stash=a index=1",
                "main=1 stash=b index=1",
                name_clash("stash"),
            ),
        ] {
            let case = Case::new(Some(last), here, there);
            let gets = gets.map(|(names, side)| (names.to_string(), side));
            assert_eq!(case.gets(None), gets, "{what}");
            for choice in [Here, There] {
                let (_, side) = case.gets(Some(choice)).expect("an answer ends each clash");
                assert_eq!(side, choice, "{what}");
            }
        }
    }

    /// `git pack-refs` moves names into one file and changes none.
    #[test]
    fn a_pack_of_names_is_no_change() {
        for (what, last, here, there, gets) in [
            (
                "packed here, a commit there",
                "main=1 x=a index=1",
                "packed:main=1 packed:x=a index=1",
                "main=2 x=a index=2",
                Ok(("main=2 x=a", There)),
            ),
            (
                "packed there, a commit here",
                "main=1 x=a index=1",
                "main=2 x=a index=2",
                "packed:main=1 packed:x=a index=1",
                Ok(("main=2 x=a", Here)),
            ),
            (
                "packed before, and a commit there",
                "packed:main=1 packed:x=a index=1",
                "packed:main=1 packed:x=a index=1",
                "packed:main=1 main=2 packed:x=a index=2",
                Ok(("main=2 x=a", There)),
            ),
            (
                "one goes out of the pack there",
                "packed:main=1 packed:x=a index=1",
                "packed:main=1 packed:x=a main=2 index=2",
                "packed:main=1 index=1",
                Ok(("main=2", Here)),
            ),
            (
                "a new pack on both, and nothing says what was there",
                "packed:main=1 packed:x=a index=1",
                "packed:main=2 packed:x=a index=2",
                "packed:main=1 packed:y=b index=1",
                name_clash("heads/main"),
            ),
        ] {
            let case = Case::new(Some(last), here, there);
            let gets = gets.map(|(names, side): (&str, Which)| (names.to_string(), side));
            assert_eq!(case.gets(None), gets, "{what}");
        }
    }

    /// Another program put an old copy of a branch into the cloud, or an older version of Vapor
    /// left it there. Nobody says that a device moved the branch back to it.
    #[test]
    fn an_older_name_that_no_device_sent_does_not_come_back() {
        const FILE: &str = "refs/heads/first";
        let last = "packed:first=3 main=1 index=1";
        for (what, last, here, there, is_unsaid, is_nowhere, gets) in [
            (
                "an older commit, and the name is packed here",
                last,
                last,
                "packed:first=3 first=2 main=1 index=1",
                true,
                false,
                Ok("first=3 main=1"),
            ),
            (
                "the same from a device, after a reset",
                last,
                last,
                "packed:first=3 first=2 main=1 index=1",
                false,
                false,
                Ok("first=2 main=1"),
            ),
            (
                "a commit that nobody has",
                last,
                last,
                "packed:first=3 first=e main=1 index=1",
                true,
                true,
                Ok("first=3 main=1"),
            ),
            (
                "one that the branch had here before an amend",
                "main=1 index=1",
                "first=b log:first=ab main=1 index=1",
                "first=a main=1 index=1",
                true,
                false,
                Ok("first=b main=1"),
            ),
            (
                "a newer one",
                "main=1 index=1",
                "first=2 main=1 index=1",
                "first=3 main=1 index=1",
                true,
                false,
                Ok("first=3 main=1"),
            ),
            (
                "one that git here never had",
                "main=1 index=1",
                "main=1 index=1",
                "first=a main=1 index=1",
                true,
                false,
                Ok("first=a main=1"),
            ),
        ] {
            let mut case = Case::new(Some(last), here, there);
            if is_unsaid {
                case.unsaid.files.insert(FILE.to_string());
            }
            if is_nowhere {
                case.unsaid.commits.insert(id('e'));
            }
            let merged = case.merged(None);
            let names = merged.as_ref().map_err(Clone::clone).map(|merged| {
                let names = merged.refs.commits.iter();
                let short = |name: &String| name.trim_start_matches("refs/heads/").to_string();
                let names = names.map(|(name, commit)| format!("{}={}", short(name), &commit[..1]));
                names.collect::<Vec<_>>().join(" ")
            });
            assert_eq!(names, gets.map(str::to_string), "{what}");
            if let Ok(merged) = merged {
                let has_the_file = merged.files.contains_key(FILE);
                let is_of_the_pack = here.contains("packed:first") && is_unsaid;
                assert_eq!(has_the_file, !is_of_the_pack, "{what}");
                assert!(merged.removes(FILE), "{what}");
                let there = case.both().refs[1].commits[FILE].clone();
                let needs_none = merged.need_no_ref.contains(&there);
                let is_older = is_unsaid && merged.refs.commits[FILE] != there;
                assert_eq!(needs_none, is_older, "{what}");
            }
        }
    }

    /// Nothing vouches for the state in the cloud, and nothing says which commit is the older
    /// one: git dropped the reflog of an amend after some months. This device keeps its names
    /// and its work tree, and the commit of the cloud gets a ref.
    #[test]
    fn in_doubt_this_device_keeps_its_state() {
        const BRANCH: &[&str] = &["refs/heads/first"];
        const ALL: &[&str] = &[
            "refs/heads/main",
            "HEAD",
            "index",
            "refs/stash",
            "logs/refs/stash",
        ];
        let on_first = "main=1 on=first index=b";
        for (what, last, here, there, unsaid, gets, side, needs) in [
            (
                "an amend, and no reflog",
                Some(on_first),
                "main=1 on=first index=b first=b",
                "main=1 on=first index=b first=a",
                BRANCH,
                "first=b main=1",
                Here,
                "a",
            ),
            (
                "a rebase of three commits",
                Some(on_first),
                "main=1 on=first index=b first=b",
                "main=1 on=first index=b first=3",
                BRANCH,
                "first=b main=1",
                Here,
                "3",
            ),
            (
                "the same with a staged file here",
                Some(on_first),
                "main=1 on=first index=b+ first=b",
                "main=1 on=first index=b first=3",
                BRANCH,
                "first=b main=1",
                Here,
                "3",
            ),
            (
                "a later commit of a branch that is not checked out",
                Some("main=1 index=1"),
                "main=1 index=1 first=2",
                "main=1 index=1 first=3",
                BRANCH,
                "first=3 main=1",
                There,
                "",
            ),
            (
                "a later commit whose reflog came first",
                Some("main=1 index=1 packed:first=3"),
                "main=1 index=1 packed:first=3 log:first=34",
                "main=1 index=1 packed:first=3 first=4",
                BRANCH,
                "first=4 main=1",
                There,
                "",
            ),
            (
                "an amend there whose reflog came first",
                Some("main=1 index=1 packed:first=3"),
                "main=1 index=1 packed:first=3 log:first=3b",
                "main=1 index=1 packed:first=3 first=b",
                BRANCH,
                "first=3 main=1",
                There,
                "b",
            ),
            (
                "one of the branch that is, and the cloud has the index of the older one",
                Some("main=1 on=first index=2"),
                "main=1 on=first index=2 first=2",
                "main=1 on=first index=2 first=3",
                BRANCH,
                "first=2 main=1",
                Here,
                "3",
            ),
            (
                "a whole copy with a later commit",
                None,
                "main=1 index=1",
                "main=2 index=2",
                ALL,
                "main=2",
                There,
                "",
            ),
            (
                "the same with a staged file here",
                None,
                "main=1 index=1+",
                "main=2 index=2",
                ALL,
                "main=1",
                Here,
                "2",
            ),
            (
                "a whole copy from before an amend, on another branch",
                None,
                "main=b index=b",
                "main=a old=c on=old index=c+",
                ALL,
                "main=b old=c",
                Here,
                "a",
            ),
            (
                "an old stash",
                None,
                "main=1 index=1 stash=b",
                "main=1 index=1 stash=a",
                ALL,
                "main=1 stash=b",
                Here,
                "a",
            ),
        ] {
            let mut case = Case::new(last, here, there);
            case.unsaid
                .files
                .extend(unsaid.iter().map(ToString::to_string));
            assert_eq!(case.gets(None), Ok((gets.to_string(), side)), "{what}");
            let merged = case.merged(None).expect("a merge");
            let mut kept = kept_after("cloud", &case.both().refs[1], &merged.refs, led_to);
            kept.retain(|_, commit| !merged.need_no_ref.contains(commit));
            let kept: String = kept.values().map(|commit| &commit[..1]).collect();
            assert_eq!(kept, needs, "{what}");
        }
    }

    /// Which of the commits `lost` the commits `from` lead to.
    fn led_to(from: Vec<String>, lost: &BTreeSet<String>) -> BTreeSet<String> {
        let leads = |lost: &&String| {
            (from.iter()).any(|from| history(from, &|commit| commit == *lost).is_some())
        };
        lost.iter().filter(leads).cloned().collect()
    }

    /// Each state here against each whole copy that nothing vouches for: nobody is asked, no
    /// name here goes back, and staged work stays.
    #[test]
    fn a_copy_of_long_ago_asks_nothing_and_takes_nothing() {
        for here in STATES {
            for there in STATES {
                let mut case = Case::new(None, here, there);
                let files = case.sides[1].files.keys().cloned();
                case.unsaid.files = files.collect();
                let what = format!("{here}, and in the cloud {there}");
                let (_, side) = case.gets(None).expect(&what);
                let merged = case.merged(None).expect(&what);
                for (name, own) in &case.both().refs[0].commits {
                    let now = &merged.refs.commits[name];
                    let is_later = history(now, &|commit| commit == own).is_some();
                    assert!(is_later, "{what}: {name}");
                }
                let has_staged = here.contains('+');
                assert!(!has_staged || side == Here || here == there, "{what}");
            }
        }
    }

    /// A name of the cloud alone whose commit nobody has does not come here, and stays there:
    /// its objects can still be on their way with another program. One that synced and was
    /// removed here goes.
    #[test]
    fn a_name_with_a_commit_that_nobody_has_stays_where_it_is() {
        for (last, there, name, is_removed) in [
            (
                "main=1 index=1",
                "main=1 index=1 gone=e",
                "refs/heads/gone",
                false,
            ),
            (
                "main=1 index=1 gone=e",
                "main=1 index=1 gone=e",
                "refs/heads/gone",
                true,
            ),
            (
                "main=1 index=1",
                "main=1 index=1 stash=e",
                "refs/stash",
                false,
            ),
            (
                "main=1 index=1 stash=e",
                "main=1 index=1 stash=e",
                "refs/stash",
                true,
            ),
        ] {
            let mut case = Case::new(Some(last), "main=1 index=1", there);
            case.unsaid.commits.insert(id('e'));
            let merged = case.merged(None).expect("a merge");
            assert!(!merged.refs.all().any(|commit| *commit == id('e')));
            assert!(!merged.files.contains_key(name), "{name}");
            for name in [name.to_string(), format!("logs/{name}")] {
                assert_eq!(merged.removes(&name), is_removed, "{last}: {name}");
                assert_eq!(merged.leaves_alone(&name), !is_removed, "{last}: {name}");
            }
        }
        // A work tree at such a commit does not go on, whoever did nothing.
        let mut case = Case::new(
            Some("main=1 index=1 log=1"),
            "main=1 index=1 log=1",
            "main=1 at=e index=e log=1e",
        );
        case.unsaid.commits.insert(id('e'));
        assert_eq!(case.merged(None).expect("a merge").work_tree, Here);
    }

    /// An old reflog of the stash names entries that this device dropped since.
    #[test]
    fn an_old_list_of_the_stash_brings_no_entry_back() {
        for (what, here, there, gets) in [
            (
                "all are dropped",
                "main=1 index=1",
                "main=1 index=1 stash-log=a",
                "",
            ),
            (
                "one more here",
                "main=1 index=1 stash=ba",
                "main=1 index=1 stash=b stash-log=c",
                "ba",
            ),
            (
                "one here",
                "main=1 index=1 stash=b",
                "main=1 index=1 stash=b stash-log=c",
                "b",
            ),
        ] {
            let last = here.replace("stash=ba", "stash=b");
            let mut case = Case::new(Some(&last), here, there);
            // The rule hid the reflog, so it never synced.
            let _ = (case.last.as_mut()).map(|last| last.files.remove(STASH[1]));
            case.unsaid.files.insert(STASH[1].to_string());
            case.unsaid.is_next_to_ours = true;
            let merged = case.merged(None).expect("a merge");
            let stash: String = merged
                .refs
                .stash
                .iter()
                .map(|commit| &commit[..1])
                .collect();
            assert_eq!(stash, gets, "{what}");
            let own = case.sides[0].files.get(STASH[1]).cloned().map(Content::Of);
            assert_eq!(merged.files.get(STASH[1]), own.as_ref(), "{what}");
            assert!(merged.removes(STASH[1]), "{what}");
        }
    }

    #[test]
    fn an_older_reflog_never_takes_the_place_of_the_one_here() {
        for (what, last, here, there, gets) in [
            ("more lines here", None, "123", "12", Here),
            ("more lines there", None, "12", "123", There),
            (
                "other lines on both, and no last sync",
                None,
                "124",
                "123",
                Here,
            ),
            ("git threw the lines away here", None, "", "12", Here),
            (
                "a line there since the last sync",
                Some("12"),
                "12",
                "123",
                There,
            ),
            (
                "a line here since the last sync",
                Some("12"),
                "123",
                "12",
                Here,
            ),
            ("git threw lines away there", Some("123"), "123", "3", There),
            ("git threw lines away here", Some("123"), "3", "123", Here),
            ("an old copy there", Some("123"), "123", "1", Here),
        ] {
            for (log, is_of_a_branch) in [("log:main", true), ("log", false)] {
                let with = |log_of: &str| format!("main=1 index=1 {log}={log_of}");
                let last = last.map_or("main=1 index=1".to_string(), with);
                let case = Case::new(Some(&last), &with(here), &with(there));
                let merged = case.merged(None).expect("a merge");
                let name = match is_of_a_branch {
                    true => "logs/refs/heads/main",
                    false => "logs/HEAD",
                };
                let wanted = Content::Of(case.sides[gets as usize].files[name].clone());
                assert_eq!(merged.files[name], wanted, "{what}: {name}");
            }
        }
    }

    /// `HEAD`, the index, and an open operation are one thing.
    #[test]
    fn a_work_tree_goes_on_where_somebody_worked() {
        for (what, last, here, there, gets) in [
            (
                "a git status here",
                Some("main=1 index=1"),
                "main=1 index=1-again",
                "main=2 index=2",
                Ok(("main=2", There)),
            ),
            (
                "a git status on both",
                Some("main=1 index=1"),
                "main=1 index=1-again",
                "main=1 index=1-more",
                Ok(("main=1", There)),
            ),
            (
                "another branch here",
                Some("main=1 x=1 index=1"),
                "main=1 x=1 on=x index=1",
                "main=1 x=1 index=1-again",
                Ok(("main=1 x=1", Here)),
            ),
            // No branch differs, and still nobody can say where both are.
            (
                "a commit on another branch here, and one there",
                Some("main=1 index=1"),
                "main=1 new=2 on=new index=2",
                "main=a index=a",
                Err(Clash::WorkTree(String::new())),
            ),
            (
                "another branch on both",
                Some("main=1 x=1 y=1 index=1"),
                "main=1 x=1 y=1 on=x index=1",
                "main=1 x=1 y=1 on=y index=1",
                Err(Clash::WorkTree(String::new())),
            ),
            (
                "a staged file here and a commit there",
                Some("main=1 index=1"),
                "main=1 index=1+",
                "main=2 index=2",
                Err(Clash::WorkTree(String::new())),
            ),
            (
                "a file that is taken out of the index here",
                Some("main=1 index=1+"),
                "main=1 index=1",
                "main=1 index=1+",
                Ok(("main=1", Here)),
            ),
            (
                "a staged file here",
                Some("main=1 index=1"),
                "main=1 index=1+",
                "main=1 index=1-again",
                Ok(("main=1", Here)),
            ),
            // The index of `x` is of a commit that the other side moved the branch from.
            (
                "the branch that is checked out here moves there",
                Some("main=1 x=1 index=1"),
                "main=1 x=1 on=x index=1",
                "main=1 x=2 index=1",
                Err(Clash::WorkTree(String::new())),
            ),
            // Two full copies that Vapor sees for the first time.
            (
                "an old copy here",
                None,
                "main=1 index=1",
                "main=2 top=3 on=top index=3",
                Ok(("main=2 top=3", There)),
            ),
            (
                "an old copy there",
                None,
                "main=3 index=3",
                "main=1 index=1",
                Ok(("main=3", Here)),
            ),
            (
                "two copies with work",
                None,
                "main=a index=a",
                "main=b index=b",
                name_clash("heads/main"),
            ),
            (
                "an old copy with a staged file",
                None,
                "main=1 index=1+",
                "main=2 index=2",
                Err(Clash::WorkTree(String::new())),
            ),
        ] {
            let case = Case::new(last, here, there);
            let gets = gets.map(|(names, side): (&str, Which)| (names.to_string(), side));
            assert_eq!(case.gets(None), gets, "{what}");
        }
    }

    /// A `git status` writes an index with a staged file again. The other device committed that
    /// file, so the entries are the same, and nobody worked here.
    #[test]
    fn an_index_with_the_entries_of_the_other_one_is_no_work() {
        for is_the_same in [true, false] {
            let mut case = Case::new(
                Some("main=1 index=1+x"),
                "main=1 index=1+again",
                "main=2 index=2",
            );
            if is_the_same {
                case.same_index.insert(String::new());
            }
            let wanted = match is_the_same {
                true => Ok(("main=2".to_string(), There)),
                false => Err(Clash::WorkTree(String::new())),
            };
            assert_eq!(case.gets(None), wanted);
        }
    }

    /// A branch can name another branch. It has no commit of its own, and nobody removed it.
    #[test]
    fn a_ref_that_names_another_ref_stays() {
        let here = "main=1 index=1 names:master=main";
        for (there, is_clear) in [
            ("main=2 index=2 names:master=main", true),
            ("main=2 index=2", true),
            ("main=2 index=2 names:master=other", false),
            ("main=2 index=2 master=2", false),
        ] {
            let merged = Case::new(Some(here), here, there).merged(None);
            assert_eq!(merged.is_ok(), is_clear, "{there}");
            let Ok(merged) = merged else {
                continue;
            };
            for name in ["refs/heads/master", "logs/refs/heads/master"] {
                assert!(!merged.removes(name) && !merged.files.contains_key(name));
            }
        }
    }

    /// Each linked worktree is a thing of its own. The data of one that a side alone has is
    /// not touched.
    #[test]
    fn a_linked_worktree_goes_its_own_way() {
        let last = "main=1 x=1 index=1 worktrees/w/HEAD=1";
        let case = Case::new(
            Some(last),
            "main=1 x=1 index=1 worktrees/w/HEAD=a worktrees/own/HEAD=b",
            "main=2 x=1 index=2 worktrees/w/HEAD=1",
        );
        let merged = case.merged(None).expect("a merge");
        assert_eq!(merged.work_tree, Which::There);
        assert_eq!(
            merged.files["worktrees/w/HEAD"],
            Content::Of(case.sides[0].files["worktrees/w/HEAD"].clone())
        );
        assert!(!merged.files.contains_key("worktrees/own/HEAD"));
        assert!(!merged.removes("worktrees/own/HEAD") && !merged.removes("ORIG_HEAD"));
        assert!(merged.removes("refs/heads/x") && merged.removes("logs/refs/heads/x"));
        let named: Vec<&str> = merged.refs.all().map(|commit| &commit[..1]).collect();
        assert_eq!(named, ["2", "1", "b", "a"]);
        let answer = case.merged(Some(Which::There)).expect("an answer");
        assert!(answer.removes("ORIG_HEAD") && answer.removes("worktrees/w/MERGE_HEAD"));
        assert!(!answer.removes("worktrees/own/HEAD"));
    }

    /// Each state against each other one, after each last one: [`Case::gets`] looks at the
    /// names, the index, and the commits of what both sides get.
    #[test]
    fn no_commit_is_without_a_name_whatever_the_states_are() {
        // Each side has each state on the disk one time, and the three answers of a case share
        // what it read of its sides. To write the states for each of the 576 cases, and to read
        // the sides six times in each, takes most of the time.
        let temp = tempfile::TempDir::new().expect("temp dir");
        let [last, here, there] = ["last", "here", "there"].map(|side| {
            let folder = temp.path().join(side);
            let mut number = 0;
            STATES.map(|entries| {
                number += 1;
                state(&folder.join(number.to_string()), entries)
            })
        });
        let mut clashes = 0;
        for last in std::iter::once(None).chain(last.iter().map(Some)) {
            for (at, here) in here.iter().enumerate() {
                for (other, there) in there.iter().enumerate() {
                    let own = tempfile::TempDir::new().expect("temp dir");
                    let case = Case::of(own, last.cloned(), [here.clone(), there.clone()]);
                    let mut both = case.both();
                    let is_clash = case.gets_of(&mut both, None).is_err();
                    clashes += usize::from(is_clash);
                    for choice in [Which::Here, Which::There] {
                        case.gets_of(&mut both, Some(choice))
                            .expect("an answer ends each clash");
                    }
                    assert!(at != other || !is_clash, "{}", STATES[at]);
                }
            }
        }
        assert!(clashes > 100, "{clashes}");
    }
}
