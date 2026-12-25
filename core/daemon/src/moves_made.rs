//! What moved while a question to the cloud was under way.
//!
//! A scan asks for the lists of its folders ahead of time, and a page of the feed is
//! read on a worker. An entry can get another name or place in between, by a move of
//! this device or by one that it followed. The answer is older than the move then, and
//! it shows the entry where it was. Each question and each move takes an order ticket
//! ([`crate::provider_jobs::order_ticket`]), so the two can be put in order.
//!
//! The notes are in memory only. A stop of the daemon ends each question too, so no
//! answer from before it is ever read.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
pub(crate) struct MovesMade {
    /// The place that an entry left: the ticket of each such move and where the entry
    /// went, the first move first.
    left: BTreeMap<PathBuf, Vec<(u64, PathBuf)>>,
    /// The place that an entry has now, with the ticket of its last move.
    taken: BTreeMap<PathBuf, u64>,
}

impl MovesMade {
    /// The entry at `from` is at `to` now, here and in the cloud. `known` is the ticket
    /// of this moment. What moved into the entry before goes along.
    pub(crate) fn note(&mut self, from: &Path, to: &Path, known: u64) {
        if from == to {
            return;
        }
        for place in at_or_under(&self.taken, from) {
            self.taken.remove(&place);
            self.taken.insert(moved_along(&place, from, to), known);
        }
        self.taken.insert(to.to_path_buf(), known);
        let moves = self.left.entry(from.to_path_buf()).or_default();
        moves.push((known, to.to_path_buf()));
    }

    /// Forgets the moves that no answer can be older than. `oldest` is the ticket of the
    /// oldest question that is under way.
    pub(crate) fn forget_before(&mut self, oldest: Option<u64>) {
        let oldest = oldest.unwrap_or(u64::MAX);
        self.taken.retain(|_, known| *known > oldest);
        self.left.retain(|_, moves| {
            moves.retain(|(known, _)| *known > oldest);
            !moves.is_empty()
        });
    }

    /// Whether an entry came to `path` after the question with the ticket `asked`.
    pub(crate) fn came_to(&self, path: &Path, asked: u64) -> bool {
        self.taken.get(path).is_some_and(|known| *known > asked)
    }

    /// The names in `folder` that an entry came to after the question `asked`.
    pub(crate) fn names_that_came_to(&self, folder: &Path, asked: u64) -> Vec<String> {
        at_or_under(&self.taken, folder)
            .into_iter()
            .filter(|place| place.parent() == Some(folder) && self.came_to(place, asked))
            .filter_map(|place| place.file_name()?.to_str().map(str::to_string))
            .collect()
    }

    /// Where the entry is that was at `path` when the question `asked` went out. `None`
    /// when neither the entry nor a folder above it moved since.
    pub(crate) fn place_now(&self, path: &Path, asked: u64) -> Option<PathBuf> {
        let (known, place) = self.next_place(path, asked)?;
        Some(self.at_the_end(place, known))
    }

    /// Whether an entry that was at `path` after the question `asked` is at `now`. One
    /// entry after the other can have left the place.
    pub(crate) fn went(&self, path: &Path, now: &Path, asked: u64) -> bool {
        let mut since = asked;
        while let Some((known, place)) = self.next_place(path, since) {
            if self.at_the_end(place, known) == now {
                return true;
            }
            since = known;
        }
        false
    }

    /// Where the first move after `since` took what was at `path`: its own move, or the
    /// one of a folder above it.
    fn next_place(&self, path: &Path, since: u64) -> Option<(u64, PathBuf)> {
        let moves = path.ancestors().filter_map(|from| {
            let moves = self.left.get(from)?;
            let (known, to) = moves.iter().find(|(known, _)| *known > since)?;
            Some((*known, from, to))
        });
        let (known, from, to) = moves.min_by_key(|(known, _, _)| *known)?;
        Some((known, moved_along(path, from, to)))
    }

    /// Where an entry is that came to `place` with the move `known`.
    fn at_the_end(&self, mut place: PathBuf, mut known: u64) -> PathBuf {
        while let Some((next, to)) = self.next_place(&place, known) {
            (known, place) = (next, to);
        }
        place
    }

    /// Whether a folder at or above `path` came there after the question `asked`.
    pub(crate) fn is_in_what_came(&self, path: &Path, asked: u64) -> bool {
        !self.taken.is_empty() && path.ancestors().any(|folder| self.came_to(folder, asked))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.taken.is_empty()
    }
}

/// The keys at `folder` and under it. Paths are in the order of their components, so
/// they are next to each other.
fn at_or_under(places: &BTreeMap<PathBuf, u64>, folder: &Path) -> Vec<PathBuf> {
    places
        .range::<Path, _>((Bound::Included(folder), Bound::Unbounded))
        .map(|(place, _)| place)
        .take_while(|place| place.starts_with(folder))
        .cloned()
        .collect()
}

/// The place of `path`, which is `from` or under it, after `from` went to `to`.
fn moved_along(path: &Path, from: &Path, to: &Path) -> PathBuf {
    match path.strip_prefix(from) {
        Ok(below) if !below.as_os_str().is_empty() => to.join(below),
        _ => to.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    /// Chains of moves: a file goes into a folder, the folder gets another name, and the
    /// file leaves it again. Each question sees the moves after it, and no other.
    #[test]
    fn an_entry_is_followed_through_each_move_after_the_question() {
        let mut moves = MovesMade::default();
        for (known, from, to) in [
            (10, "a", "docs/a"),
            (20, "docs", "papers"),
            (30, "papers/a", "b"),
            // Another entry takes the first name, and goes too.
            (40, "a", "c"),
        ] {
            moves.note(&at(from), &at(to), known);
        }
        for (asked, path, now) in [
            (5, "a", Some("b")),
            (15, "docs/a", Some("b")),
            (15, "docs/other", Some("papers/other")),
            (25, "papers/a", Some("b")),
            (35, "a", Some("c")),
            (45, "a", None),
            (5, "elsewhere", None),
        ] {
            assert_eq!(
                moves.place_now(&at(path), asked),
                now.map(at),
                "{asked} {path}"
            );
        }
        for (place, came) in [
            ("b", true),
            ("c", true),
            ("papers", true),
            ("papers/a", false),
        ] {
            assert_eq!(moves.came_to(&at(place), 5), came, "{place}");
        }
        // Two entries left the first name, and both are followed.
        for (asked, now, went) in [(5, "b", true), (5, "c", true), (15, "b", false)] {
            assert_eq!(moves.went(&at("a"), &at(now), asked), went, "{asked} {now}");
        }
        assert!(moves.is_in_what_came(&at("papers/deep/er"), 15));
        assert!(!moves.is_in_what_came(&at("papers/deep/er"), 25));

        moves.forget_before(Some(35));
        assert_eq!(moves.place_now(&at("docs/a"), 5), None);
        assert!(moves.came_to(&at("c"), 35) && !moves.came_to(&at("b"), 5));
        moves.forget_before(None);
        assert!(moves.is_empty());
    }
}
