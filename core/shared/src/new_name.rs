//! The name that a file gets in the place of one that a side cannot hold:
//! `plan 3-4.pdf` for `plan 3/4.pdf`. The question shows it before the
//! answer, and the answer gives it, so both take it from here.

use unicode_normalization::char::{is_combining_mark, is_public_assigned};

/// What stands in the place of a sign that cannot be in a name.
const IN_ITS_PLACE: char = '-';
/// The longest name that a disk takes, in UTF-16 units. Measured on macOS:
/// APFS, HFS+, exFAT, and FAT32 count that way.
pub const LONGEST_ON_A_DISK: usize = 255;
/// How long a name is after a cut. The rest is room for a number and for
/// what the name of a conflict copy adds.
const LONGEST_AFTER_A_CUT: usize = 200;
/// The same for a disk that counts the bytes of a name, as those of Linux do,
/// where a letter can take three of them.
const SHORTEST_CUT: usize = 72;
/// A longer text after the last dot is a part of the name and no ending.
const LONGEST_ENDING: usize = 20;
/// A name that nothing has. A look at it compares one name of its folder, so it lists
/// the folder and nothing under it. That is how a question about the names of a folder
/// follows a change there.
pub const NAME_OF_NOTHING: &str = "\u{2215}";

/// The new name for `name`: each sign that no path can carry, and each letter
/// that is `unknown` to the disk, is a `-`; a name that the disk `refuses` as too
/// long loses the end of its stem; and a name that is taken gets a number before
/// its ending.
pub fn new_name(
    name: &str,
    unknown: impl Fn(char) -> bool,
    refuses: impl Fn(&str) -> bool,
    is_taken: impl Fn(&str) -> bool,
) -> String {
    let is_a_place = matches!(name, "." | "..");
    let clean: String = name
        .chars()
        .map(|sign| match sign {
            '/' | '\\' | '\0' => IN_ITS_PLACE,
            sign if is_a_place || unknown(sign) => IN_ITS_PLACE,
            sign => sign,
        })
        .collect();
    let that_fits = |name: &str, number: u64| match with_number(name, number) {
        long if refuses(&long) => cut(name, &shown(number), SHORTEST_CUT),
        fits => fits,
    };
    let clean = that_fits(&clean, 1);
    (1..)
        .map(|number| that_fits(&clean, number))
        .find(|candidate| !is_taken(candidate))
        .unwrap_or(clean)
}

/// `name` with ` (number)` before its ending. The first one has no number, so 1
/// gives the name itself, as long as a disk takes it.
pub fn with_number(name: &str, number: u64) -> String {
    let (stem, ending) = split(name);
    let shown = shown(number);
    match format!("{stem}{shown}{ending}") {
        whole if units(&whole) <= LONGEST_ON_A_DISK => whole,
        _ => cut(name, &shown, LONGEST_AFTER_A_CUT),
    }
}

fn shown(number: u64) -> String {
    match number {
        1 => String::new(),
        number => format!(" ({number})"),
    }
}

/// The stem and the ending. A leading dot is a part of the stem.
fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && units(&name[at..]) <= LONGEST_ENDING => name.split_at(at),
        _ => (name, ""),
    }
}

/// `name` with `number` before its ending, and `longest` units at most. A start of only
/// spaces is no name, and one or two dots stand for a place.
fn cut(name: &str, number: &str, longest: usize) -> String {
    let (stem, ending) = split(name);
    let room = longest - units(number) - units(ending);
    let start = match the_start_of(stem, room).trim_end() {
        "" | "." | ".." => "-",
        start => start,
    };
    format!("{start}{number}{ending}")
}

/// The longest start of `text` that has `room` UTF-16 units at most and ends
/// between two letters as a person sees them: an accent stays with its letter,
/// and an emoji of several parts stays whole.
fn the_start_of(text: &str, room: usize) -> &str {
    let (mut used, mut end) = (0, 0);
    let mut before = None;
    for (at, sign) in text.char_indices() {
        if before.is_none_or(|before| is_a_new_letter(before, sign)) {
            end = at;
        }
        used += sign.len_utf16();
        if used > room {
            return &text[..end];
        }
        before = Some(sign);
    }
    text
}

fn is_a_new_letter(before: char, sign: char) -> bool {
    const JOINS: char = '\u{200d}';
    let is_half_a_flag = |sign: char| matches!(sign, '\u{1f1e6}'..='\u{1f1ff}');
    let goes_with_the_one_before = is_combining_mark(sign)
        || sign == JOINS
        // The colour of a skin, and what follows the first part of a Korean letter.
        || matches!(sign, '\u{1f3fb}'..='\u{1f3ff}' | '\u{1160}'..='\u{11ff}' | '\u{d7b0}'..='\u{d7ff}');
    !goes_with_the_one_before
        && before != JOINS
        && !(is_half_a_flag(before) && is_half_a_flag(sign))
}

/// Whether a disk can refuse `letter` because it is newer than the system.
/// A letter that has been in Unicode for years is in no doubt, so a name with
/// accents costs nothing.
pub fn can_be_unknown(letter: char) -> bool {
    letter.len_utf16() > 1 || !is_public_assigned(letter)
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(name: &str, taken: &[&str]) -> String {
        new_name(
            name,
            |letter| letter == '\u{378}',
            |_| false,
            |name| taken.contains(&name),
        )
    }

    #[test]
    fn each_sign_that_no_side_can_hold_gets_one_in_its_place() {
        for (name, new) in [
            ("plan 3/4.pdf", "plan 3-4.pdf"),
            ("1/2/3.txt", "1-2-3.txt"),
            ("a\\b.txt", "a-b.txt"),
            ("a\0b.txt", "a-b.txt"),
            ("new\u{378}letter.txt", "new-letter.txt"),
            (".", "-"),
            ("..", "--"),
            ("...", "..."),
            ("2024/2025", "2024-2025"),
            ("fine.txt", "fine.txt"),
        ] {
            assert_eq!(with(name, &[]), new, "{name:?}");
        }
    }

    #[test]
    fn a_name_that_is_taken_gets_the_first_free_number_before_its_ending() {
        for (name, taken, new) in [
            ("a/b.txt", &["a-b.txt"][..], "a-b (2).txt"),
            ("a/b.txt", &["a-b.txt", "a-b (2).txt"], "a-b (3).txt"),
            ("a/b", &["a-b"], "a-b (2)"),
            (".env", &[".env"], ".env (2)"),
            ("a.tar.gz", &["a.tar.gz"], "a.tar (2).gz"),
            (
                "Dear Mr. Smith, how are you today",
                &["Dear Mr. Smith, how are you today"],
                "Dear Mr. Smith, how are you today (2)",
            ),
        ] {
            assert_eq!(with(name, taken), new, "{name:?}");
        }
    }

    #[test]
    fn a_cut_never_leaves_an_empty_name_or_a_place() {
        for name in [" ".repeat(300), format!("..{}x", " ".repeat(300))] {
            assert_eq!(new_name(&name, |_| false, |_| false, |_| false), "-");
        }
    }

    /// A disk that counts bytes takes a name of 85 Chinese letters, and not with a number.
    #[test]
    fn a_number_fits_on_a_disk_that_counts_bytes() {
        let name = "\u{8a71}".repeat(85);
        let new = new_name(&name, |_| false, |name| name.len() > 255, |new| new == name);
        assert!(new.len() <= 255 && new.ends_with(" (2)"), "{new}");
    }

    /// The length is the one that a disk counts, so a cut never parts a letter of two units.
    #[test]
    fn a_name_that_is_too_long_loses_the_end_of_its_stem_only() {
        let long = |letter: &str, times: usize| format!("{}.txt", letter.repeat(times));
        for (name, taken, new) in [
            (long("a", 251), vec![], long("a", 251)),
            (long("a", 252), vec![], long("a", 196)),
            (
                long("a", 252),
                vec![long("a", 196)],
                format!("{} (2).txt", "a".repeat(196)),
            ),
            (
                long("a", 251),
                vec![long("a", 251)],
                format!("{} (2).txt", "a".repeat(192)),
            ),
            (long("\u{65e5}", 251), vec![], long("\u{65e5}", 251)),
            (long("\u{1f600}", 126), vec![], long("\u{1f600}", 98)),
            (
                format!("{} b", "a".repeat(199)) + &"c".repeat(80),
                vec![],
                "a".repeat(199),
            ),
        ] {
            let taken: Vec<&str> = taken.iter().map(String::as_str).collect();
            let got = with(&name, &taken);
            assert_eq!(got, new, "{} units", units(&name));
            assert!(units(&got) <= LONGEST_ON_A_DISK);
        }
    }

    /// ext4 takes 255 bytes, and each of these letters has three.
    #[test]
    fn a_disk_that_counts_bytes_gets_a_shorter_name() {
        let name = format!("{}.txt", "\u{65e5}".repeat(251));
        let new = new_name(&name, |_| false, |name| name.len() > 255, |_| false);
        assert_eq!(new, format!("{}.txt", "\u{65e5}".repeat(68)));
        assert!(with_number(&new, 12).len() <= 255);
    }

    #[test]
    fn a_cut_leaves_each_letter_whole() {
        let ends = |end: &str| format!("{}{end}{}", "a".repeat(198), "b".repeat(80));
        let kept = "a".repeat(198);
        for (what, letter) in [
            ("an accent of its own", "e\u{301}\u{323}"),
            ("a family", "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"),
            ("a skin", "\u{1f44d}\u{1f3fd}"),
            ("a flag", "\u{1f1ea}\u{1f1f8}"),
            ("a heart in colour", "\u{2764}\u{fe0f}\u{200d}\u{1f525}"),
            ("a Korean letter in parts", "\u{1112}\u{1161}\u{11ab}"),
        ] {
            assert_eq!(with(&ends(letter), &[]), kept, "{what}");
        }
        assert_eq!(
            with(&ends("e\u{301}"), &[]),
            format!("{kept}e\u{301}"),
            "it fits"
        );
    }

    #[test]
    fn a_letter_of_years_ago_is_in_no_doubt() {
        for letter in "áéíóúüñçßøłžαж中日한ا€–…“”".chars() {
            assert!(!can_be_unknown(letter), "{letter:?}");
        }
        for letter in ['\u{378}', '\u{ffff}', '\u{1fae9}'] {
            assert!(can_be_unknown(letter), "{letter:?}");
        }
    }
}
