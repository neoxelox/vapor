//! Whether the index of a git repository has something staged that no commit has.
//!
//! `git add` with no commit changes only the index, and so does the `git status` of
//! an editor, which writes the times of the files again. The bytes of the two look
//! alike. So the entries are compared with the tree of the commit that `HEAD` is at.

use std::rc::Rc;

use vapor_shared::constants::repository;

use crate::git_objects::{MODE_OF_A_FOLDER, TreeEntry, text_of};

/// One file of the index.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub mode: u32,
    pub path: Vec<u8>,
    pub id: String,
}

/// What an index holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Index {
    pub entries: Vec<Entry>,
    /// A conflict of a merge is open, or a file is only announced with `git add -N`.
    pub is_unfinished: bool,
    /// The tree that git noted for all entries. `git add` takes the note away.
    pub tree: Option<String>,
    /// Whether each file has its entry here. Else another file has some of them
    /// (`core.splitIndex`), or one entry stands for a folder (`index.sparse`), and only the note
    /// of git says something.
    pub is_whole: bool,
}

/// Reads the index of a repository whose ids have `id_bytes` bytes, in version 2, 3, or
/// 4. `None` for one that it cannot read: a damaged one, or an unknown form.
pub fn index_in(content: &[u8], id_bytes: usize) -> Option<Index> {
    index_with_paths_of(repository::INDEX_BYTES_AT_MOST, content, id_bytes)
}

/// [`index_in`], with paths of `most` bytes together. In version 4 a few bytes can stand for a
/// long path.
fn index_with_paths_of(most: u64, content: &[u8], id_bytes: usize) -> Option<Index> {
    let end = content.len().checked_sub(id_bytes)?;
    let content = &content[..end];
    let number = |at: usize| {
        let bytes = content.get(at..at + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    if content.get(..4)? != b"DIRC" {
        return None;
    }
    let version = number(4).filter(|version| (2..=4).contains(version))?;
    let count = number(8)? as usize;
    // Each entry has 62 bytes and more.
    if count > content.len() / 42 {
        return None;
    }
    let mut index = Index {
        entries: Vec::with_capacity(count),
        is_unfinished: false,
        tree: None,
        is_whole: true,
    };
    let mut at = 12;
    let mut bytes_of_paths = 0;
    for _ in 0..count {
        let mode = number(at + 24)?;
        let id = content.get(at + 40..at + 40 + id_bytes)?;
        let mut name_at = at + 40 + id_bytes + 2;
        let flags = u16::from_be_bytes(content.get(name_at - 2..name_at)?.try_into().ok()?);
        index.is_unfinished |= flags & 0x3000 != 0;
        if flags & 0x4000 != 0 {
            let more = u16::from_be_bytes(content.get(name_at..name_at + 2)?.try_into().ok()?);
            index.is_unfinished |= more & 0x2000 != 0;
            name_at += 2;
        }
        let mut path = Vec::new();
        if version == 4 {
            // The path shares its beginning with the one before.
            let last = index.entries.last().map(|entry| entry.path.as_slice());
            let last = last.unwrap_or_default();
            let mut byte = *content.get(name_at)?;
            let mut cut = usize::from(byte & 0x7f);
            name_at += 1;
            while byte & 0x80 != 0 {
                byte = *content.get(name_at)?;
                cut = cut.checked_add(1)?.checked_mul(0x80)? | usize::from(byte & 0x7f);
                name_at += 1;
            }
            path.extend_from_slice(last.get(..last.len().checked_sub(cut)?)?);
        }
        let length = content.get(name_at..)?.iter().position(|byte| *byte == 0)?;
        path.extend_from_slice(&content[name_at..name_at + length]);
        bytes_of_paths += path.len() as u64;
        if bytes_of_paths > most || path.len() > repository::PATH_BYTES_AT_MOST {
            return None;
        }
        let after = name_at + length;
        at = match version {
            4 => after + 1,
            // Zero bytes up to a multiple of 8, and one at least.
            _ => at + (after - at) / 8 * 8 + 8,
        };
        index.entries.push(Entry {
            mode,
            path,
            id: text_of(id),
        });
    }
    while at < content.len() {
        let name = content.get(at..at + 4)?;
        let size = number(at + 4)? as usize;
        let part = content.get(at + 8..(at + 8).checked_add(size)?)?;
        match name {
            b"TREE" => index.tree = tree_of_all(part, id_bytes),
            b"link" | b"sdir" => index.is_whole = false,
            // git says so too: a name that begins with another letter is no note that a
            // reader can pass over.
            [b'A'..=b'Z', ..] => {}
            _ => return None,
        }
        at += 8 + size;
    }
    Some(index)
}

/// The first note is for all entries: an empty name, a zero byte, how many entries it
/// is for (`-1` when they changed since), how many notes are under it, and the tree.
fn tree_of_all(notes: &[u8], id_bytes: usize) -> Option<String> {
    let rest = notes.strip_prefix(b"\0")?;
    let end = rest.iter().position(|byte| *byte == b'\n')?;
    let (count, _) = std::str::from_utf8(&rest[..end]).ok()?.split_once(' ')?;
    count.parse::<u64>().ok()?;
    let id = rest.get(end + 1..end + 1 + id_bytes)?;
    Some(text_of(id))
}

/// An old repository has files with other rights in its trees. git keeps only whether the owner
/// can run the file.
fn mode_in_an_index(mode: u32) -> u32 {
    match (mode & 0o170_000, mode & 0o100) {
        (0o100_000, 0) => 0o100_644,
        (0o100_000, _) => 0o100_755,
        _ => mode,
    }
}

impl Index {
    /// Whether the entries are exactly the files of the tree `head`, by the answers of
    /// `tree`. `None` when a tree cannot be read, or when there are very many of them. With no
    /// commit yet, `head` is `None`.
    pub fn is_of(
        &self,
        head: Option<&str>,
        tree: &dyn Fn(&str) -> Option<Vec<TreeEntry>>,
    ) -> Option<bool> {
        self.is_of_with(repository::TREES_READ_AT_MOST, head, tree)
    }

    /// [`Self::is_of`], with `most` trees.
    fn is_of_with(
        &self,
        most: usize,
        head: Option<&str>,
        tree: &dyn Fn(&str) -> Option<Vec<TreeEntry>>,
    ) -> Option<bool> {
        if self.is_unfinished {
            return Some(false);
        }
        if head.is_some() && self.tree.as_deref() == head {
            return Some(true);
        }
        if !self.is_whole {
            return None;
        }
        let Some(head) = head else {
            return Some(self.entries.is_empty());
        };
        let mut entries = self.entries.iter();
        // Each file of a tree has an entry of its own, and each folder has one in it at least.
        // So no more names than these can be in the trees.
        let mut names_left: usize = self.entries.iter().map(|entry| entry.path.len()).sum();
        let mut trees_left = most;
        // The files of a tree with the folder that they are in, in the order of the index: a
        // folder has its place by its name with a `/`. The last one of the list is next.
        let mut next: Vec<(Rc<Vec<u8>>, TreeEntry)> = Vec::new();
        let mut folder = Some((Vec::new(), head.to_string()));
        loop {
            if let Some((path, id)) = folder.take() {
                trees_left = trees_left.checked_sub(1)?;
                let files = tree(&id)?;
                let names: usize = files.iter().map(|file| file.name.len()).sum();
                if next.len() + files.len() > entries.len() || names > names_left {
                    return Some(false);
                }
                names_left -= names;
                let path = Rc::new(path);
                next.extend(files.into_iter().rev().map(|file| (path.clone(), file)));
            }
            let Some((above, entry)) = next.pop() else {
                return Some(entries.len() == 0);
            };
            let mut path = [above.as_slice(), &entry.name].concat();
            if entry.mode == MODE_OF_A_FOLDER {
                // The content of a folder can name the folder itself, so the entries lead the
                // way: each folder has the next one of them in it.
                path.push(b'/');
                let next_own = entries.as_slice().first();
                if !next_own.is_some_and(|own| own.path.starts_with(&path)) {
                    return Some(false);
                }
                folder = Some((path, entry.id));
                continue;
            }
            let is_the_same = entries.next().is_some_and(|own| {
                (own.mode, &own.path, &own.id) == (mode_in_an_index(entry.mode), &path, &entry.id)
            });
            if !is_the_same {
                return Some(false);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod for_tests {
    /// An index as git writes it: each file with its mode, its path, its id as one
    /// letter, and its stage.
    pub(crate) fn index_with(
        version: u32,
        files: &[(u32, &str, char, u16)],
        tree: Option<char>,
    ) -> Vec<u8> {
        let mut content = b"DIRC".to_vec();
        content.extend(version.to_be_bytes());
        content.extend((files.len() as u32).to_be_bytes());
        let of = |letter: char| [letter.to_digit(16).expect("a digit") as u8 * 0x11; 20];
        let mut last = "";
        for (mode, path, id, stage) in files {
            let begin = content.len();
            content.extend([7; 24]);
            content.extend(mode.to_be_bytes());
            content.extend([7; 12]);
            content.extend(of(*id));
            content.extend(((stage << 12) | path.len() as u16).to_be_bytes());
            if version == 4 {
                let shared = path.bytes().zip(last.bytes()).take_while(|(a, b)| a == b);
                let shared = shared.count();
                content.push((last.len() - shared) as u8);
                content.extend(path[shared..].bytes());
                content.push(0);
                last = path;
            } else {
                content.extend(path.bytes());
                let size = content.len() - begin;
                content.extend(vec![0; 8 - size % 8]);
            }
        }
        let mut note = b"\0".to_vec();
        match tree {
            Some(tree) => {
                note.extend(format!("{} 0\n", files.len()).bytes());
                note.extend(of(tree));
            }
            None => note.extend(b"-1 0\n"),
        }
        content.extend(b"TREE");
        content.extend((note.len() as u32).to_be_bytes());
        content.extend(note);
        content.extend([0; 20]);
        content
    }
}

#[cfg(test)]
mod tests {
    use super::for_tests::index_with;
    use super::*;

    const FILE: u32 = 0o100_644;

    type Files = Vec<(u32, &'static str, char, u16)>;

    fn id(letter: char) -> String {
        letter.to_string().repeat(40)
    }

    /// `a.txt`, `lib/x.c`, `lib/y.c`, and `lib.c`, which stands before `lib/` in the
    /// index and after `lib` in no order that a name alone gives.
    fn trees(tree: &str) -> Option<Vec<TreeEntry>> {
        let entry = |mode, name: &str, letter| TreeEntry {
            mode,
            name: name.as_bytes().to_vec(),
            id: id(letter),
        };
        match tree.chars().next()? {
            'e' => Some(vec![
                entry(FILE, "a.txt", '1'),
                entry(FILE, "lib.c", '2'),
                entry(MODE_OF_A_FOLDER, "lib", 'f'),
            ]),
            'f' => Some(vec![entry(FILE, "x.c", '3'), entry(0o100_755, "y.c", '4')]),
            _ => None,
        }
    }

    const FILES: [(u32, &str, char, u16); 4] = [
        (FILE, "a.txt", '1', 0),
        (FILE, "lib.c", '2', 0),
        (FILE, "lib/x.c", '3', 0),
        (0o100_755, "lib/y.c", '4', 0),
    ];

    fn is_of(index: &[u8], head: Option<char>) -> Option<bool> {
        let head = head.map(id);
        index_in(index, 20)?.is_of(head.as_deref(), &trees)
    }

    #[test]
    fn only_staged_work_makes_an_index_differ_from_its_commit() {
        for version in [2, 3, 4] {
            let index = |change: &dyn Fn(&mut Files)| {
                let mut files = FILES.to_vec();
                change(&mut files);
                index_with(version, &files, None)
            };
            let as_committed = index(&|_| {});
            assert_eq!(is_of(&as_committed, Some('e')), Some(true), "{version}");
            let staged: [(&str, Vec<u8>); 7] = [
                ("another content", index(&|files| files[2].2 = '9')),
                ("another mode", index(&|files| files[0].0 = 0o100_755)),
                (
                    "a new file",
                    index(&|files| files.push((FILE, "z", '9', 0))),
                ),
                (
                    "a new first file",
                    index(&|files| files.insert(0, (FILE, "A", '9', 0))),
                ),
                ("a removed file", index(&|files| files.truncate(3))),
                ("another name", index(&|files| files[1].1 = "lib.d")),
                ("an open conflict", index(&|files| files[1].3 = 2)),
            ];
            for (what, index) in staged {
                assert_eq!(is_of(&index, Some('e')), Some(false), "{version}: {what}");
            }
            // The note of git about all entries is enough.
            let noted = index_with(version, &FILES, Some('d'));
            assert_eq!(is_of(&noted, Some('d')), Some(true));
            assert_eq!(
                is_of(&noted, Some('e')),
                Some(true),
                "and no reason against it"
            );
            assert_eq!(
                is_of(&as_committed, Some('d')),
                None,
                "a tree that is not here"
            );
            assert_eq!(is_of(&as_committed, None), Some(false), "no commit yet");
        }
        assert_eq!(is_of(&index_with(2, &[], None), None), Some(true));
    }

    #[test]
    fn an_index_that_cannot_be_read_whole_is_no_answer() {
        let whole = index_with(3, &FILES, Some('e'));
        assert!(index_in(&whole, 20).is_some());
        for cut in 0..whole.len() - 1 {
            // It ends in the middle, or in the note about the tree.
            let read = index_in(&whole[..cut], 20);
            assert!(
                read.is_none_or(|index| index.tree.is_none()),
                "cut at {cut}"
            );
        }
        // A form to come, and a note alone: git passes over one whose name begins with a capital
        // letter. Then a part of the entries in another file, and folders as entries. Of these
        // only the note of git about all entries says something.
        for (note, answers) in [
            ("new!", None),
            ("NEW!", Some([Some(true), Some(false)])),
            ("link", Some([Some(true), None])),
            ("sdir", Some([Some(true), None])),
        ] {
            let mut noted = whole[..whole.len() - 20].to_vec();
            noted.extend([note.as_bytes(), b"\0\0\0\x01x"].concat());
            noted.extend([0; 20]);
            let index = index_in(&noted, 20);
            let found = index.map(|index| {
                [Some('e'), None].map(|head| index.is_of(head.map(id).as_deref(), &trees))
            });
            assert_eq!(found, answers, "{note}");
        }
        let mut another = whole.clone();
        another[7] = 5;
        assert_eq!(index_in(&another, 20), None, "a version to come");
        assert_eq!(index_in(b"DIRC\0\0\0\x02\xff\xff\xff\xff", 0), None);
    }

    /// A tree of an old repository has files that a group can write. git writes the usual mode
    /// into the index.
    #[test]
    fn an_old_mode_of_a_file_is_no_staged_work() {
        for (in_the_tree, in_the_index, is_the_same) in [
            (0o100_664, FILE, true),
            (0o100_775, 0o100_755, true),
            (0o100_664, 0o100_755, false),
            (0o120_000, FILE, false),
            (0o160_000, 0o160_000, true),
        ] {
            let index = index_with(2, &[(in_the_index, "a", '1', 0)], None);
            let tree = |_: &str| {
                Some(vec![TreeEntry {
                    mode: in_the_tree,
                    name: b"a".to_vec(),
                    id: id('1'),
                }])
            };
            let answer = index_in(&index, 20)
                .expect("an index")
                .is_of(Some(&id('e')), &tree);
            assert_eq!(answer, Some(is_the_same), "{in_the_tree:o}");
        }
    }

    /// git writes none of these, and another device can send them.
    #[test]
    fn a_crafted_repository_takes_no_end_and_no_memory() {
        let index = index_in(&index_with(2, &FILES, None), 20).expect("an index");
        let in_itself = |_: &str| {
            Some(vec![TreeEntry {
                mode: MODE_OF_A_FOLDER,
                name: b"a".to_vec(),
                id: id('e'),
            }])
        };
        assert_eq!(index.is_of(Some(&id('e')), &in_itself), Some(false));
        let deep = index_in(&index_with(2, &[(FILE, "a/a/a/b", '1', 0)], None), 20);
        let answer = deep.expect("an index").is_of(Some(&id('e')), &in_itself);
        assert_eq!(answer, Some(false));
        // Version 4: one long path, and then entries that are the same again in one byte.
        let long = "a".repeat(4_000);
        let mut content = index_with(4, &[(FILE, "x", '1', 0)], None);
        content.truncate(12 + 62);
        content.push(0);
        content.extend(long.bytes());
        content.push(0);
        let again = [&content[12..12 + 62], &[0, 0]].concat();
        (0..100).for_each(|_| content.extend(&again));
        content[8..12].copy_from_slice(&101u32.to_be_bytes());
        content.extend([0; 20]);
        assert!(index_with_paths_of(404_000, &content, 20).is_some());
        assert_eq!(index_with_paths_of(403_999, &content, 20), None);
        // A length that does not fit into a number.
        let mut content = index_with(4, &[(FILE, "x", '1', 0)], None);
        content.splice(
            12 + 62..12 + 63,
            [[0x80].as_slice(), &[0xfe; 8], &[0xff, 0]].concat(),
        );
        assert_eq!(index_in(&content, 20), None);
    }
    /// A small tree can stand for very many long paths, and a deep one for very many trees.
    #[test]
    fn a_crafted_tree_ends_the_work_before_it_grows() {
        let folder = (MODE_OF_A_FOLDER, "a", 'f');
        for (what, files, tree) in [
            (
                "more files than entries",
                &["a/b"][..],
                &[folder, (FILE, "c", '1')][..],
            ),
            (
                "longer names",
                &["a/b", "c"],
                &[folder, (FILE, "a long name", '1')],
            ),
        ] {
            let files: Files = files.iter().map(|path| (FILE, *path, '1', 0)).collect();
            let index = index_in(&index_with(2, &files, None), 20).expect("an index");
            let read = std::cell::Cell::new(0);
            let trees = |_: &str| {
                read.set(read.get() + 1);
                let entry = |(mode, name, letter): &(u32, &str, char)| TreeEntry {
                    mode: *mode,
                    name: name.as_bytes().to_vec(),
                    id: id(*letter),
                };
                Some(tree.iter().map(entry).collect())
            };
            assert_eq!(index.is_of(Some(&id('e')), &trees), Some(false), "{what}");
            assert_eq!(read.get(), 1, "{what}");
        }
        let index = index_in(&index_with(2, &FILES, None), 20).expect("an index");
        let answers = [1, 2].map(|most| index.is_of_with(most, Some(&id('e')), &trees));
        assert_eq!(answers, [None, Some(true)]);
        // No device has a file with such a path.
        let path = |length| "a".repeat(length).leak();
        for (length, is_read) in [(4_000, true), (repository::PATH_BYTES_AT_MOST + 1, false)] {
            let index = index_with(2, &[(FILE, path(length), '1', 0)], None);
            assert_eq!(index_in(&index, 20).is_some(), is_read, "{length}");
        }
    }
}
