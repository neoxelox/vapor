//! Reads the commits and the folders ("trees") of a git repository, loose or in a
//! pack. It starts no git, writes nothing, and only a worker uses it.
//!
//! The files are of another program, and another device can have sent them. So
//! each size has a bound, and what does not fit the format is an answer too:
//! `None`, which never counts as "it is not so". The same holds for each other answer
//! that something is not here: it can be in a place or in a form that this does not read,
//! such as the objects of another repository (`objects/info/alternates`) or a list of the
//! version 1. A pack that git writes after the first look at the packs is not seen. Only "yes"
//! is a proof. A replacement (`git replace`) is not followed, as in `git gc`.

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use vapor_shared::constants::repository;

/// The objects that a history and a folder are made of, and the others.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Commit,
    Tree,
    /// It names another object, most of the time a commit: `git tag -a`.
    Tag,
    Other,
}

/// One entry of a tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TreeEntry {
    pub mode: u32,
    pub name: Vec<u8>,
    pub id: String,
}

/// A mode with these bits is a folder.
pub const MODE_OF_A_FOLDER: u32 = 0o040_000;

/// The folder `objects` of a repository, for one run of a worker.
pub struct Objects {
    git: PathBuf,
    folder: PathBuf,
    packs: RefCell<Option<Packs>>,
}

/// The packs of a repository. A process of macOS can have few files open, and a repository
/// many packs, so only those that were used last are open.
struct Packs {
    lists: Vec<PathBuf>,
    /// The last one used first.
    open: VecDeque<(PathBuf, Pack)>,
    /// How many packs can still be opened. With very many of them each id that is in none
    /// costs all.
    opens_left: usize,
}

struct Pack {
    list: File,
    pack: File,
}

const OPEN_AT_MOST: usize = 16;

impl Objects {
    pub fn of(git: &Path) -> Self {
        Self {
            git: git.to_path_buf(),
            folder: git.join("objects"),
            packs: RefCell::default(),
        }
    }

    /// Whether the object `id` is found on this device. Its content is not read.
    pub fn has(&self, id: &str) -> bool {
        // A loss of power can leave a file with nothing in it.
        let is_loose = |file: std::fs::Metadata| file.is_file() && file.len() > 0;
        is_an_id(id)
            && (self.loose(id).metadata().is_ok_and(is_loose)
                || self.in_a_pack(id, |_, _| Some(())).is_some())
    }

    /// Whether git reads objects of another repository too, which nobody looks for here.
    pub fn are_at_another_place_too(&self) -> bool {
        let list = self.folder.join("info/alternates");
        list.metadata().is_ok_and(|found| found.len() > 0)
    }

    /// The commits at which git ends the history now, and what `git gc` keeps with it: the
    /// ones of a shallow clone, and those with other parents by hand (`info/grafts`). `None`
    /// when a list is there and cannot be read: each commit can be an end then.
    fn ends(&self) -> Option<BTreeSet<String>> {
        let mut ends = BTreeSet::new();
        for list in ["shallow", "info/grafts"] {
            let file = match File::open(self.git.join(list)) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                file => file.ok()?,
            };
            let mut text = Vec::new();
            let most = repository::OBJECT_BYTES_AT_MOST;
            file.take(most + 1).read_to_end(&mut text).ok()?;
            if text.len() as u64 > most {
                return None;
            }
            let text = String::from_utf8_lossy(&text);
            let commits = (text.lines()).filter_map(|line| line.split_whitespace().next());
            ends.extend(commits.map(str::to_string));
        }
        Some(ends)
    }

    /// The first commit that `is_it` says "yes" to, of `from` and the commits that it goes
    /// back to. Only a commit that can be read counts. One that cannot ends its line of the
    /// history, so a commit that is found is a proof, and with none nothing is said.
    pub fn first_in_history(&self, from: &str, is_it: &dyn Fn(&str) -> bool) -> Option<String> {
        let mut found = None;
        self.walk([from.to_string()], &mut |commit| {
            let is_found = is_it(commit);
            if is_found {
                found = Some(commit.to_string());
            }
            is_found
        });
        found
    }

    /// Which commits of `wanted` one of the commits `from` leads to. About the others nothing
    /// is said: a line of the history can end early.
    pub fn led_to(
        &self,
        from: impl IntoIterator<Item = String>,
        wanted: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        self.walk(from, &mut |commit| {
            found.extend(wanted.get(commit).cloned());
            found.len() == wanted.len()
        });
        found
    }

    /// Shows `is_enough` each commit once, the nearest ones first, until it says "yes".
    fn walk(
        &self,
        from: impl IntoIterator<Item = String>,
        is_enough: &mut dyn FnMut(&str) -> bool,
    ) {
        let mut next: VecDeque<String> = from.into_iter().collect();
        let mut seen: BTreeSet<String> = next.iter().cloned().collect();
        let most = seen.len() + repository::COMMITS_READ_AT_MOST;
        let ends = self.ends();
        while let Some(id) = next.pop_front() {
            let before = match self.read(&id) {
                Some((Kind::Commit, content)) => commit_in(&content).map(|(_, parents)| parents),
                Some((Kind::Tag, content)) => tagged_in(&content).map(|object| vec![object]),
                _ => None,
            };
            let Some(before) = before else {
                continue;
            };
            if is_enough(&id) {
                return;
            }
            if ends.as_ref().is_none_or(|ends| ends.contains(&id)) {
                continue;
            }
            for id in before {
                if seen.len() < most && seen.insert(id.clone()) {
                    next.push_back(id);
                }
            }
        }
    }

    /// The tree and the parents of the commit `id`.
    pub fn commit(&self, id: &str) -> Option<(String, Vec<String>)> {
        match self.read(id)? {
            (Kind::Commit, content) => commit_in(&content),
            _ => None,
        }
    }

    pub fn tree(&self, id: &str) -> Option<Vec<TreeEntry>> {
        match self.read(id)? {
            (Kind::Tree, content) => tree_in(&content, id.len() / 2),
            _ => None,
        }
    }

    fn read(&self, id: &str) -> Option<(Kind, Vec<u8>)> {
        if !is_an_id(id) {
            return None;
        }
        // An object can be here two times, and one of the two can be damaged.
        let loose = File::open(self.loose(id)).ok();
        loose
            .and_then(|file| loose_object_in(BufReader::new(file)))
            .or_else(|| self.in_a_pack(id, |pack, at| packed_object_at(pack, id.len() / 2, at)))
    }

    fn loose(&self, id: &str) -> PathBuf {
        let (folder, name) = id.split_at(2);
        self.folder.join(folder).join(name)
    }

    /// The first that `then` says about a pack that has the object `id`, and its place there.
    fn in_a_pack<T>(&self, id: &str, then: impl Fn(&mut Pack, u64) -> Option<T>) -> Option<T> {
        let mut packs = self.packs.borrow_mut();
        let packs = packs.get_or_insert_with(|| Packs::in_the(&self.folder.join("pack")));
        let look = |pack: &mut Pack| pack.place_of(id).and_then(|at| then(pack, at));
        for number in 0..packs.open.len() {
            let found = look(&mut packs.open[number].1);
            if found.is_some() {
                let used = packs.open.remove(number)?;
                packs.open.push_front(used);
                return found;
            }
        }
        let is_open = |list: &PathBuf| packs.open.iter().any(|(open, _)| open == list);
        let others: Vec<PathBuf> = (packs.lists.iter())
            .filter(|list| !is_open(list))
            .cloned()
            .collect();
        for list in others {
            packs.opens_left = packs.opens_left.checked_sub(1)?;
            let Some(mut pack) = Pack::of(&list) else {
                continue;
            };
            let found = look(&mut pack);
            if found.is_some() {
                packs.open.truncate(OPEN_AT_MOST - 1);
                packs.open.push_front((list, pack));
                return found;
            }
        }
        None
    }
}

impl Packs {
    fn in_the(folder: &Path) -> Self {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let files = entries.map(|entry| entry.path());
        let lists = files.filter(|path| path.extension() == Some(OsStr::new("idx")));
        Self {
            lists: lists.collect(),
            open: VecDeque::new(),
            opens_left: repository::PACKS_OPENED_AT_MOST,
        }
    }
}

/// The place of the object `id` in the pack of this list: `None` for a list that
/// cannot be read, and `Some(None)` when it does not have the object. The list
/// (version 2, which git writes since 2008) is 8 bytes, 256 numbers of 4 bytes that say
/// how many ids begin with that byte or a smaller one, the ids in their order, a
/// checksum of 4 bytes for each, and a place of 4 bytes for each. A place with its
/// highest bit set is the number of one of 8 bytes after them.
pub fn place_in(mut list: impl Read + Seek, id: &str) -> Option<Option<u64>> {
    let id = bytes_of(id)?;
    let size = id.len() as u64;
    let mut read = |at: u64, bytes: &mut [u8]| -> Option<()> {
        list.seek(SeekFrom::Start(at)).ok()?;
        list.read_exact(bytes).ok()
    };
    let mut head = [0; 8];
    read(0, &mut head)?;
    if head != *b"\xfftOc\0\0\0\x02" {
        return None;
    }
    let ids_at = 8 + 256 * 4;
    let mut number = |at: u64| -> Option<u64> {
        let mut bytes = [0; 4];
        read(at, &mut bytes)?;
        Some(u64::from(u32::from_be_bytes(bytes)))
    };
    let first = u64::from(*id.first()?);
    let all = number(8 + 255 * 4)?;
    let mut from = match first {
        0 => 0,
        first => number(8 + (first - 1) * 4)?,
    };
    let mut to = number(8 + first * 4)?;
    if from > to || to > all {
        return None;
    }
    let place = loop {
        if from >= to {
            return Some(None);
        }
        let middle = from + (to - from) / 2;
        let mut found = vec![0; id.len()];
        read(ids_at + middle * size, &mut found)?;
        match found.cmp(&id) {
            std::cmp::Ordering::Equal => break middle,
            std::cmp::Ordering::Less => from = middle + 1,
            std::cmp::Ordering::Greater => to = middle,
        }
    };
    let places_at = ids_at + all * (size + 4);
    let mut bytes = [0; 4];
    read(places_at + place * 4, &mut bytes)?;
    let at = u32::from_be_bytes(bytes);
    if at & 0x8000_0000 == 0 {
        return Some(Some(u64::from(at)));
    }
    let mut bytes = [0; 8];
    read(
        places_at + all * 4 + u64::from(at & 0x7fff_ffff) * 8,
        &mut bytes,
    )?;
    Some(Some(u64::from_be_bytes(bytes)))
}

impl Pack {
    fn of(list: &Path) -> Option<Self> {
        Some(Self {
            pack: File::open(list.with_extension("pack")).ok()?,
            list: File::open(list).ok()?,
        })
    }

    fn place_of(&mut self, id: &str) -> Option<u64> {
        place_in(&mut self.list, id).flatten()
    }
}

/// Where a pack keeps an object that is written as a change of another one.
enum Base {
    At(u64),
    Of(String),
}

fn packed_object_at(pack: &mut Pack, id_bytes: usize, at: u64) -> Option<(Kind, Vec<u8>)> {
    let mut at = at;
    let mut changes = Vec::new();
    let mut bytes = 0;
    let (kind, mut content) = loop {
        let (found, content) = one_packed_object(&mut pack.pack, id_bytes, at)?;
        bytes += content.len() as u64;
        if bytes > repository::OBJECT_BYTES_AT_MOST {
            return None;
        }
        match found {
            Ok(kind) => break (kind, content),
            Err(base) => {
                changes.push(content);
                if changes.len() > repository::CHANGES_OF_AN_OBJECT_AT_MOST {
                    return None;
                }
                at = match base {
                    Base::At(back) => at.checked_sub(back).filter(|base| *base < at)?,
                    Base::Of(id) => pack.place_of(&id)?,
                };
            }
        }
    };
    for change in changes.iter().rev() {
        content = changed(&content, change)?;
    }
    Some((kind, content))
}

/// The object at `at` in a pack: a byte with its kind and 4 bits of its size, 7 more
/// bits in each next byte, where the object that it changes is, and the packed bytes.
fn one_packed_object(
    pack: &mut File,
    id_bytes: usize,
    at: u64,
) -> Option<(Result<Kind, Base>, Vec<u8>)> {
    pack.seek(SeekFrom::Start(at)).ok()?;
    let mut pack = BufReader::new(pack);
    let mut byte = || {
        let mut byte = [0];
        pack.read_exact(&mut byte).ok()?;
        Some(byte[0])
    };
    let head = byte()?;
    let mut size = u64::from(head & 0x0f);
    let mut more = head & 0x80 != 0;
    let mut shift = 4;
    while more {
        let next = byte()?;
        size |= u64::from(next & 0x7f).checked_shl(shift)?;
        shift += 7;
        more = next & 0x80 != 0;
    }
    if size > repository::OBJECT_BYTES_AT_MOST {
        return None;
    }
    let found = match (head >> 4) & 7 {
        1 => Ok(Kind::Commit),
        2 => Ok(Kind::Tree),
        3 => Ok(Kind::Other),
        4 => Ok(Kind::Tag),
        6 => {
            let mut next = byte()?;
            let mut back = u64::from(next & 0x7f);
            while next & 0x80 != 0 {
                next = byte()?;
                back = back.checked_add(1)?.checked_mul(0x80)? | u64::from(next & 0x7f);
            }
            Err(Base::At(back))
        }
        7 => {
            let id: Option<Vec<u8>> = (0..id_bytes).map(|_| byte()).collect();
            Err(Base::Of(text_of(&id?)))
        }
        _ => return None,
    };
    let content = unpacked(&mut pack, size)?;
    (content.len() as u64 == size).then_some((found, content))
}

/// The packed bytes of `from`, when they are `most` at most.
fn unpacked(from: impl Read, most: u64) -> Option<Vec<u8>> {
    let mut content = Vec::new();
    let mut unpacked = flate2::read::ZlibDecoder::new(from).take(most + 1);
    unpacked.read_to_end(&mut content).ok()?;
    (content.len() as u64 <= most).then_some(content)
}

/// `base` with the change `change`: the sizes of both, and then steps. A step copies a
/// part of `base`, or brings new bytes.
pub fn changed(base: &[u8], change: &[u8]) -> Option<Vec<u8>> {
    let mut steps = change.iter().copied();
    let mut size = || {
        let (mut size, mut shift) = (0u64, 0);
        loop {
            let byte = steps.next()?;
            size |= u64::from(byte & 0x7f).checked_shl(shift)?;
            shift += 7;
            if byte & 0x80 == 0 {
                return Some(size);
            }
        }
    };
    if size()? != base.len() as u64 {
        return None;
    }
    let wanted = size().filter(|size| *size <= repository::OBJECT_BYTES_AT_MOST)?;
    let mut content = Vec::new();
    while let Some(step) = steps.next() {
        if step & 0x80 != 0 {
            let mut number = |bits: std::ops::Range<u32>| {
                let mut number = 0usize;
                for (at, bit) in bits.enumerate() {
                    if step & (1 << bit) != 0 {
                        number |= usize::from(steps.next()?) << (8 * at);
                    }
                }
                Some(number)
            };
            let from = number(0..4)?;
            let count = match number(4..7)? {
                0 => 0x1_0000,
                count => count,
            };
            content.extend_from_slice(base.get(from..from.checked_add(count)?)?);
        } else if step == 0 {
            return None;
        } else {
            let before = content.len();
            content.extend(steps.by_ref().take(usize::from(step)));
            if content.len() - before != usize::from(step) {
                return None;
            }
        }
        if content.len() as u64 > wanted {
            return None;
        }
    }
    (content.len() as u64 == wanted).then_some(content)
}

/// The kind and the content of a loose object: `commit <size>`, a zero byte, and the
/// content. One that is cut short has less than it says.
pub fn loose_object_in(object: impl Read) -> Option<(Kind, Vec<u8>)> {
    let content = unpacked(object, repository::OBJECT_BYTES_AT_MOST)?;
    let end = content.iter().position(|byte| *byte == 0)?;
    let (kind, size) = std::str::from_utf8(&content[..end]).ok()?.split_once(' ')?;
    if size.parse() != Ok(content.len() - end - 1) {
        return None;
    }
    let kind = match kind {
        "commit" => Kind::Commit,
        "tree" => Kind::Tree,
        "tag" => Kind::Tag,
        _ => Kind::Other,
    };
    Some((kind, content[end + 1..].to_vec()))
}

/// The tree and the parents that the content of a commit names: one line for the tree,
/// and one line for each parent.
pub fn commit_in(content: &[u8]) -> Option<(String, Vec<String>)> {
    let mut lines = content.split(|byte| *byte == b'\n');
    let id_after = |line: &[u8], word: &str| {
        let id = std::str::from_utf8(line).ok()?.strip_prefix(word)?;
        is_an_id(id).then(|| id.to_string())
    };
    let tree = id_after(lines.next()?, "tree ")?;
    let parents = lines.map_while(|line| id_after(line, "parent "));
    Some((tree, parents.collect()))
}

/// The object that the content of a tag names, in its first line.
pub fn tagged_in(content: &[u8]) -> Option<String> {
    let line = content.split(|byte| *byte == b'\n').next()?;
    let id = std::str::from_utf8(line).ok()?.strip_prefix("object ")?;
    is_an_id(id).then(|| id.to_string())
}

/// The entries of a tree: the mode, a space, the name, a zero byte, and the id.
pub fn tree_in(content: &[u8], id_bytes: usize) -> Option<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let end = rest.iter().position(|byte| *byte == 0)?;
        let space = rest[..end].iter().position(|byte| *byte == b' ')?;
        let mode = std::str::from_utf8(&rest[..space]).ok()?;
        let id = rest.get(end + 1..end + 1 + id_bytes)?;
        entries.push(TreeEntry {
            mode: u32::from_str_radix(mode, 8).ok()?,
            name: rest[space + 1..end].to_vec(),
            id: text_of(id),
        });
        rest = &rest[end + 1 + id_bytes..];
    }
    Some(entries)
}

pub(crate) fn text_of(id: &[u8]) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bytes_of(id: &str) -> Option<Vec<u8>> {
    let byte = |at: usize| u8::from_str_radix(id.get(at..at + 2)?, 16).ok();
    (0..id.len()).step_by(2).map(byte).collect()
}

/// The id of an object, by SHA-1 or by SHA-256. It becomes a part of a path.
/// The id of zeros stands for no commit.
pub(crate) fn is_an_id(text: &str) -> bool {
    let is_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    let is_long_enough = matches!(text.len(), 40 | 64);
    is_long_enough && text.bytes().all(is_hex) && text.bytes().any(|byte| byte != b'0')
}

/// Writes objects as git does, for the tests of this crate.
#[cfg(test)]
pub(crate) mod for_tests {
    use super::*;
    use std::io::Write;

    pub(crate) fn packed(content: &[u8]) -> Vec<u8> {
        let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        packed.write_all(content).expect("write");
        packed.finish().expect("finish")
    }

    pub(crate) fn write_object(git: &Path, id: &str, kind: &str, content: &[u8]) {
        let folder = git.join("objects").join(&id[..2]);
        std::fs::create_dir_all(&folder).expect("folder");
        let head = format!("{kind} {}\0", content.len());
        std::fs::write(
            folder.join(&id[2..]),
            packed(&[head.as_bytes(), content].concat()),
        )
        .expect("write");
    }

    pub(crate) fn commit_text(tree: &str, parents: &[String]) -> Vec<u8> {
        let mut text = format!("tree {tree}\n");
        for parent in parents {
            text += &format!("parent {parent}\n");
        }
        // A message can look like a parent.
        text += &format!("author A <a@example.com> 1 +0100\n\nparent {:040x}\n", 77);
        text.into_bytes()
    }

    pub(crate) fn write_commit(git: &Path, id: &str, parents: &[String]) {
        let text = commit_text(&"9".repeat(40), parents);
        write_object(git, id, "commit", &text);
    }

    pub(crate) fn write_tree(git: &Path, id: &str, entries: &[(u32, &str, &str)]) {
        let mut content = Vec::new();
        for (mode, name, id) in entries {
            content.extend(format!("{mode:o} {name}\0").bytes());
            content.extend(bytes_of(id).expect("an id"));
        }
        write_object(git, id, "tree", &content);
    }

    /// How an object is in a pack.
    pub(crate) enum As {
        Whole(u8),
        ChangeOf(&'static str, bool),
    }

    /// Writes a pack with its list. The objects come in this order.
    pub(crate) fn write_pack(git: &Path, objects: &[(String, As, Vec<u8>)]) {
        let folder = git.join("objects/pack");
        std::fs::create_dir_all(&folder).expect("folder");
        let mut pack = b"PACK\0\0\0\x02\0\0\0\0".to_vec();
        let mut places = std::collections::BTreeMap::new();
        for (id, how, content) in objects {
            let at = pack.len();
            let kind = match how {
                As::Whole(kind) => *kind,
                As::ChangeOf(_, true) => 6,
                As::ChangeOf(_, false) => 7,
            };
            let mut size = content.len();
            let mut byte = (kind << 4) | (size & 0x0f) as u8;
            size >>= 4;
            while size > 0 {
                pack.push(byte | 0x80);
                byte = (size & 0x7f) as u8;
                size >>= 7;
            }
            pack.push(byte);
            match how {
                As::Whole(_) => {}
                As::ChangeOf(base, true) => {
                    let mut back: usize = at - places[&base.repeat(40)];
                    let mut bytes = vec![(back & 0x7f) as u8];
                    back >>= 7;
                    while back > 0 {
                        back -= 1;
                        bytes.insert(0, 0x80 | (back & 0x7f) as u8);
                        back >>= 7;
                    }
                    pack.extend(bytes);
                }
                As::ChangeOf(base, false) => pack.extend(bytes_of(&base.repeat(40)).expect("id")),
            }
            pack.extend(packed(content));
            places.insert(id.clone(), at);
        }
        std::fs::write(folder.join("pack-1.pack"), pack).expect("write");
        let ids: Vec<Vec<u8>> = places.keys().map(|id| bytes_of(id).expect("id")).collect();
        let mut list = b"\xfftOc\0\0\0\x02".to_vec();
        for first in 0..=255u8 {
            let count = ids.iter().filter(|id| id[0] <= first).count() as u32;
            list.extend(count.to_be_bytes());
        }
        list.extend(ids.concat());
        list.extend(vec![0; 4 * ids.len()]);
        for at in places.values() {
            list.extend((*at as u32).to_be_bytes());
        }
        std::fs::write(folder.join("pack-1.idx"), list).expect("write");
    }
}

#[cfg(test)]
mod tests {
    use super::for_tests::*;
    use super::*;

    fn id(number: usize) -> String {
        format!("{number:040x}")
    }

    fn commit(git: &Path, number: usize, parents: &[usize]) {
        let parents: Vec<String> = parents.iter().map(|parent| id(*parent)).collect();
        write_commit(git, &id(number), &parents);
    }

    #[test]
    fn a_commit_is_in_the_history_when_the_parents_lead_to_it() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path();
        // 1 - 2 - 4 (a merge of 2 and 3) - 5, and 6 is on its own.
        commit(git, 1, &[]);
        commit(git, 2, &[1]);
        commit(git, 3, &[1]);
        commit(git, 4, &[2, 3]);
        commit(git, 5, &[4]);
        commit(git, 6, &[1]);
        let leads_to = |from: usize, wanted: usize| {
            let wanted = id(wanted);
            let objects = Objects::of(git);
            let found = objects.first_in_history(&id(from), &|commit| commit == wanted);
            let of_many = objects.led_to([id(98), id(from)], &[wanted, id(97)].into());
            assert_eq!(found.is_some(), !of_many.is_empty());
            found.is_some()
        };
        for (from, wanted, leads) in [
            (5, 5, true),
            (5, 1, true),
            (5, 3, true),
            (3, 5, false),
            (6, 5, false),
            // The message of each commit names 77.
            (5, 77, false),
            // Nobody has it.
            (99, 1, false),
        ] {
            assert_eq!(leads_to(from, wanted), leads, "{from} {wanted}");
        }
        // A commit that is not here ends its line, and the other line goes on.
        std::fs::remove_file(git.join("objects/00").join(&id(2)[2..])).expect("remove");
        assert!(leads_to(5, 1));
        std::fs::remove_file(git.join("objects/00").join(&id(3)[2..])).expect("remove");
        assert!(!leads_to(5, 1));
        assert!(!leads_to(5, 3), "a parent that is only named");
    }

    /// `git clone --depth 1` and a later fetch: a commit names its parent, and for git it is
    /// not in the history. `git gc` throws the parent away when nothing else names it.
    #[test]
    fn the_history_ends_where_git_ends_it() {
        for list in ["shallow", "info/grafts"] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let git = temp.path();
            commit(git, 1, &[]);
            commit(git, 2, &[1]);
            commit(git, 3, &[2]);
            let leads_to = |from: usize, wanted: usize| {
                let wanted = id(wanted);
                let found =
                    Objects::of(git).first_in_history(&id(from), &|commit| commit == wanted);
                found.is_some()
            };
            assert!(leads_to(3, 1));
            std::fs::create_dir_all(git.join("info")).expect("folder");
            std::fs::write(git.join(list), format!("{}\n", id(2))).expect("write");
            assert!(
                leads_to(3, 2) && !leads_to(3, 1) && !leads_to(2, 1),
                "{list}"
            );
        }
    }

    /// With a list that cannot be read whole, `git gc` can end the history anywhere.
    #[test]
    fn with_no_word_about_the_ends_no_parent_counts() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path();
        commit(git, 1, &[]);
        commit(git, 2, &[1]);
        commit(git, 3, &[2]);
        let objects = Objects::of(git);
        let led_to = || {
            let found = objects.led_to([id(3)], &(1..=3).map(id).collect());
            (1..=3)
                .filter(|number| found.contains(&id(*number)))
                .collect::<Vec<_>>()
        };
        assert_eq!(led_to(), [1, 2, 3]);
        // The list is made while the reader is in use.
        let list = git.join("shallow");
        std::fs::create_dir(&list).expect("a folder, which is no list");
        assert_eq!(led_to(), [3]);
        std::fs::remove_dir_all(&list).expect("remove");
        let file = File::create(&list).expect("a list");
        (file.set_len(repository::OBJECT_BYTES_AT_MOST + 1)).expect("a very long one");
        assert_eq!(led_to(), [3]);
        // git takes a tab too, and reads past a comment in another encoding.
        std::fs::create_dir(git.join("info")).expect("folder");
        let grafts = [
            b"# \xe9\n".as_slice(),
            id(2).as_bytes(),
            b"\t",
            id(9).as_bytes(),
        ]
        .concat();
        std::fs::write(git.join("info/grafts"), grafts).expect("write");
        std::fs::remove_file(&list).expect("remove");
        assert_eq!(led_to(), [2, 3]);
    }

    /// A loss of power or a bad disk leaves such a file, and git reads the other copy.
    #[test]
    fn a_damaged_copy_of_an_object_does_not_hide_a_whole_one() {
        let text = commit_text(&"9".repeat(40), &[id(1)]);
        let head = format!("commit {}\0", text.len());
        let cut = [head.as_bytes(), &text[..text.len() - 1]].concat();
        for damaged_pack in [1, 2] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let git = temp.path();
            let loose = git.join("objects/00").join(&id(2)[2..]);
            std::fs::create_dir_all(loose.parent().expect("a folder")).expect("folder");
            std::fs::write(&loose, for_tests::packed(&cut)).expect("write");
            assert_eq!(Objects::of(git).commit(&id(2)), None, "it is cut short");
            let folder = git.join("objects/pack");
            for number in [1, 2] {
                write_pack(git, &[(id(2), As::Whole(1), text.clone())]);
                for end in ["idx", "pack"] {
                    let to = folder.join(format!("pack-of-{number}.{end}"));
                    std::fs::rename(folder.join(format!("pack-1.{end}")), to).expect("rename");
                }
            }
            let damaged = folder.join(format!("pack-of-{damaged_pack}.pack"));
            std::fs::write(damaged, [0; 40]).expect("write");
            let found = Objects::of(git).commit(&id(2));
            assert_eq!(found, Some(("9".repeat(40), vec![id(1)])));
            std::fs::write(&loose, "").expect("write");
            assert!(Objects::of(git).has(&id(2)));
            std::fs::remove_dir_all(&folder).expect("remove");
            assert!(!Objects::of(git).has(&id(2)), "an empty file");
        }
    }

    #[test]
    fn a_tag_leads_to_the_commit_that_it_names() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path();
        commit(git, 1, &[]);
        commit(git, 2, &[1]);
        let tag = format!("object {}\ntype commit\ntag v1\n\nversion one\n", id(2));
        write_object(git, &id(3), "tag", tag.as_bytes());
        let objects = Objects::of(git);
        let wanted = [id(1), id(2), id(3)].into();
        assert_eq!(objects.led_to([id(3)], &wanted), wanted);
        assert_eq!(objects.commit(&id(3)), None, "a tag is no commit");
    }

    /// The commits from which a walk begins do not count for its limit.
    #[test]
    fn a_walk_from_many_commits_still_goes_back() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path();
        commit(git, 1, &[]);
        commit(git, 2, &[1]);
        let many = (0..repository::COMMITS_READ_AT_MOST).map(|number| id(1_000 + number));
        let wanted = [id(1)].into();
        let led_to = Objects::of(git).led_to(many.chain([id(2)]), &wanted);
        assert_eq!(led_to, wanted);
    }

    /// More packs than files that can be open at one time.
    #[test]
    fn a_repository_can_have_many_packs() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path();
        let packs = OPEN_AT_MOST + 5;
        for number in 1..=packs {
            let parents: Vec<String> = (number > 1).then(|| id(number - 1)).into_iter().collect();
            let text = commit_text(&"9".repeat(40), &parents);
            write_pack(git, &[(id(number), As::Whole(1), text)]);
            for end in ["idx", "pack"] {
                let folder = git.join("objects/pack");
                let to = folder.join(format!("pack-of-{number}.{end}"));
                std::fs::rename(folder.join(format!("pack-1.{end}")), to).expect("rename");
            }
        }
        let objects = Objects::of(git);
        for _ in 0..2 {
            let found = objects.first_in_history(&id(packs), &|commit| commit == id(1));
            assert!(found.is_some());
        }
        let opens_left = |left: Option<usize>| {
            let mut packs = objects.packs.borrow_mut();
            let packs = packs.as_mut().expect("the packs");
            assert_eq!(packs.open.len(), OPEN_AT_MOST);
            packs.opens_left = left.unwrap_or(packs.opens_left);
            packs.opens_left
        };
        // An id that is nowhere costs all the packs that are not open. That has an end too.
        opens_left(Some(8));
        assert!(!objects.has(&id(99)) && opens_left(None) == 3);
        assert!(!objects.has(&id(98)) && opens_left(None) == 0);
        assert!(objects.has(&id(1)), "in a pack that is open");
    }

    /// Right after a commit its folders are loose too.
    #[test]
    fn the_files_of_a_loose_folder_come_with_their_modes() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path();
        let entries = [
            (0o100_755, "run me.sh", "a".repeat(40)),
            (MODE_OF_A_FOLDER, "src", "b".repeat(40)),
        ];
        let as_written = entries
            .each_ref()
            .map(|(mode, name, id)| (*mode, *name, id.as_str()));
        write_tree(git, &id(7), &as_written);
        let objects = Objects::of(git);
        let found = objects.tree(&id(7)).expect("a folder");
        let found = found.into_iter().map(|entry| {
            let name = String::from_utf8(entry.name).expect("text");
            (entry.mode, name, entry.id)
        });
        let wanted = entries.map(|(mode, name, id)| (mode, name.to_string(), id));
        assert_eq!(found.collect::<Vec<_>>(), wanted);
        assert_eq!(objects.commit(&id(7)), None, "a folder is no commit");
        assert_eq!(objects.tree(&id(8)), None, "nobody has it");
    }

    /// Changes `base` into a text that begins with it and ends with `end`.
    fn change(base: &[u8], end: &[u8]) -> Vec<u8> {
        let size = |mut size: usize| {
            let mut bytes = Vec::new();
            while size > 0x7f {
                bytes.push(0x80 | (size & 0x7f) as u8);
                size >>= 7;
            }
            bytes.push(size as u8);
            bytes
        };
        let mut change = [size(base.len()), size(base.len() + end.len())].concat();
        let count = base.len();
        change.extend([0x80 | 0x10 | 0x20, (count & 0xff) as u8, (count >> 8) as u8]);
        change.push(end.len() as u8);
        change.extend(end);
        change
    }

    /// `git gc` packed the history, and wrote some commits as a change of another one.
    #[test]
    fn a_pack_has_whole_objects_and_changes_of_others() {
        for by_its_place in [true, false] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let git = temp.path();
            let [a, b, c] = ["a", "b", "c"].map(|letter| letter.repeat(40));
            let first = commit_text(&"9".repeat(40), std::slice::from_ref(&b));
            let ends = [b"more words\n".as_slice(), b"and more\n"];
            let second = [first.as_slice(), ends[0]].concat();
            let tree = [b"100644 a.txt\0".as_slice(), &[0xaa; 20]].concat();
            write_pack(
                git,
                &[
                    (c.clone(), As::Whole(1), first.clone()),
                    (
                        a.clone(),
                        As::ChangeOf("c", by_its_place),
                        change(&first, ends[0]),
                    ),
                    (
                        "d".repeat(40),
                        As::ChangeOf("a", by_its_place),
                        change(&second, ends[1]),
                    ),
                    ("9".repeat(40), As::Whole(2), tree),
                ],
            );
            let objects = Objects::of(git);
            let whole = [second.as_slice(), ends[1]].concat();
            assert_eq!(objects.read(&a), Some((Kind::Commit, second)));
            assert_eq!(objects.read(&"d".repeat(40)), Some((Kind::Commit, whole)));
            assert!(objects.has(&a) && !objects.has(&b));
            let (tree, parents) = objects.commit(&a).expect("a commit");
            assert_eq!(parents, [b]);
            let entry = TreeEntry {
                mode: 0o100_644,
                name: b"a.txt".to_vec(),
                id: "a".repeat(40),
            };
            assert_eq!(objects.tree(&tree), Some(vec![entry]));
            assert_eq!(objects.commit(&tree), None, "a tree is no commit");
        }
    }

    /// A place after the first 2 GB is in a table of its own.
    #[test]
    fn a_list_says_the_place_of_each_object() {
        let mut list = b"\xfftOc\0\0\0\x02".to_vec();
        for first in 0..=255u32 {
            let count = [0u32, 2][usize::from(first >= 0xaa)];
            list.extend(count.to_be_bytes());
        }
        list.extend([[0xaa; 20], [0xaa; 20]].concat());
        list[8 + 1024 + 39] = 0xbb;
        list.extend([0; 8]);
        list.extend(12u32.to_be_bytes());
        list.extend(0x8000_0000u32.to_be_bytes());
        list.extend(5_000_000_000u64.to_be_bytes());
        let place = |list: &[u8], id: &str| place_in(std::io::Cursor::new(list), id);
        let last = format!("{}bb", "a".repeat(38));
        assert_eq!(place(&list, &"a".repeat(40)), Some(Some(12)));
        assert_eq!(place(&list, &last), Some(Some(5_000_000_000)));
        assert_eq!(place(&list, &"b".repeat(40)), Some(None));
        assert_eq!(
            place(&list[..1080], &last),
            None,
            "a list that is cut short"
        );
        assert_eq!(place(b"another file", &last), None);
    }

    /// The bytes come from another device. Nothing of them is an end of the daemon.
    #[test]
    fn what_does_not_fit_the_format_is_no_answer() {
        let base = b"0123456789";
        let whole = change(base, b"end");
        assert_eq!(
            changed(base, &whole).as_deref(),
            Some(&b"0123456789end"[..])
        );
        for cut in 0..whole.len() {
            assert_eq!(changed(base, &whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(changed(b"another", &whole), None);
        for (steps, why) in [
            (&[10, 1, 0][..], "a step of no kind"),
            (&[10, 5, 0x91, 8, 5], "past the end"),
            (&[10, 2, 0x90, 5], "more than it says"),
            (&[0xff; 12], "a size with no end"),
        ] {
            assert_eq!(changed(base, steps), None, "{why}");
        }
        assert_eq!(tree_in(b"100644 a\0short", 20), None);
        assert_eq!(tree_in(b"no zero byte", 20), None);
        assert_eq!(tree_in(b"", 20), Some(Vec::new()));
        assert_eq!(commit_in(b"parent x\n"), None);
        assert_eq!(loose_object_in(&b"not packed"[..]), None);
        assert_eq!(tagged_in(b"object HEAD\n"), None);
        for name in ["", "../../x", "HEAD", &"A".repeat(40), &"0".repeat(40)] {
            assert!(!is_an_id(name), "{name}");
        }
        assert!(is_an_id(&"0a".repeat(32)), "SHA-256");
    }
}
