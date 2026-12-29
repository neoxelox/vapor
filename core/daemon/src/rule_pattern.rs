//! A glob of a rule, ready to be compared with a path.
//!
//! The text comes from [`crate::rule_glob`], which writes a rule of git in the
//! signs of the `globset` crate. This reads those signs as the crate does, and
//! a test holds the two against each other. The crate makes one automaton of
//! all globs, and each thread that asks it needs a working copy: with the rules
//! of some hundred ignore files, hundreds of megabytes. A pattern here is
//! compared as it is, so many threads can ask one with no memory of their own.

#[derive(Debug, Eq, PartialEq)]
enum Token {
    /// These bytes.
    Text(Box<[u8]>),
    /// One byte of a name.
    AnyByte,
    /// Any bytes of one name, also none.
    Star,
    /// One byte of a set. A class can name a character of more bytes, and it
    /// matches one of them then, as in the crate.
    OneOf(Box<ByteSet>),
    /// `**/` at the start: the path, or what is after a `/` in it.
    AtAnyDepth,
    /// `/**/`: one `/`, or two with any names between them.
    AnyFolders,
    /// `/**` at the end: a `/` and all that follows.
    AllBelow,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ByteSet([u64; 4]);

impl ByteSet {
    pub(crate) const ALL: Self = Self([u64::MAX; 4]);

    pub(crate) fn add(&mut self, from: u8, to: u8) {
        for byte in from..=to {
            self.0[usize::from(byte / 64)] |= 1 << (byte % 64);
        }
    }

    pub(crate) fn add_all_of(&mut self, other: Self) {
        for (bits, more) in self.0.iter_mut().zip(other.0) {
            *bits |= more;
        }
    }

    pub(crate) fn holds(&self, byte: u8) -> bool {
        self.0[usize::from(byte / 64)] & (1 << (byte % 64)) != 0
    }
}

/// See the module.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct RulePattern {
    tokens: Box<[Token]>,
}

impl RulePattern {
    /// Reads `glob`. An error for a text that is no glob.
    pub(crate) fn new(glob: &str) -> Result<Self, String> {
        let mut tokens: Vec<Token> = Vec::new();
        let mut text: Vec<u8> = Vec::new();
        let mut rest = glob.chars().peekable();
        let mut before = None;
        while let Some(sign) = rest.next() {
            let plain = match sign {
                '\\' => Some(rest.next().ok_or("nothing follows the `\\` at its end")?),
                '?' | '*' | '[' => None,
                sign => Some(sign),
            };
            if let Some(plain) = plain {
                text.extend(plain.encode_utf8(&mut [0; 4]).as_bytes());
                before = Some(plain);
                continue;
            }
            let is_folders = sign == '*' && rest.next_if_eq(&'*').is_some();
            let is_at_start = tokens.is_empty() && text.is_empty();
            let follows_a_folder = is_at_start || before == Some('/');
            let ends_a_name = matches!(rest.peek(), None | Some('/'));
            before = Some(sign);
            if !(is_folders && follows_a_folder && ends_a_name) {
                push_text(&mut tokens, &mut text);
                tokens.push(match sign {
                    '?' => Token::AnyByte,
                    '*' => Token::Star,
                    _ => Token::OneOf(Box::new(class(&mut rest)?)),
                });
                continue;
            }
            let is_last = rest.next().is_none();
            if !is_last {
                before = Some('/');
            }
            if is_at_start {
                tokens.push(Token::AtAnyDepth);
                continue;
            }
            // The `/` before the stars is a part of them, or of the stars before.
            if text.pop().is_some() {
                push_text(&mut tokens, &mut text);
                tokens.push(match is_last {
                    true => Token::AllBelow,
                    false => Token::AnyFolders,
                });
            } else if is_last && tokens.last() == Some(&Token::AnyFolders) {
                tokens.pop();
                tokens.push(Token::AllBelow);
            }
        }
        push_text(&mut tokens, &mut text);
        Ok(Self {
            tokens: tokens.into(),
        })
    }

    /// The text that the pattern is, when it has no wildcard.
    pub(crate) fn as_plain_text(&self) -> Option<&str> {
        match &*self.tokens {
            [Token::Text(text)] => std::str::from_utf8(text).ok(),
            _ => None,
        }
    }

    /// The bytes that each path of the pattern starts with one of; `None`
    /// when it can be any.
    pub(crate) fn first_bytes(&self) -> Option<ByteSet> {
        Self::one_of(self.tokens.first()?, |text| text.first())
    }

    /// The bytes that each path of the pattern ends with one of.
    pub(crate) fn last_bytes(&self) -> Option<ByteSet> {
        Self::one_of(self.tokens.last()?, |text| text.last())
    }

    fn one_of(token: &Token, end: impl Fn(&[u8]) -> Option<&u8>) -> Option<ByteSet> {
        match token {
            Token::Text(text) => end(text).map(|byte| {
                let mut set = ByteSet::default();
                set.add(*byte, *byte);
                set
            }),
            Token::OneOf(set) => Some(**set),
            _ => None,
        }
    }

    /// Whether the pattern names `path`, all of it.
    #[inline]
    pub(crate) fn names(&self, path: &str) -> bool {
        let path = path.as_bytes();
        match &*self.tokens {
            [Token::AtAnyDepth] => true,
            // Most rules have plain text at an end, and most paths have not.
            [Token::Text(start), ..] if !path.starts_with(start) => false,
            [.., Token::Text(end)] if !path.ends_with(end) => false,
            tokens => Self::tokens_name(tokens, path),
        }
    }

    fn tokens_name(tokens: &[Token], path: &[u8]) -> bool {
        let (mut token, mut at) = (0, 0);
        // Where to go on when the rest does not match: the token after the last
        // star with the byte that the star takes next, and the token after the
        // last `**/` with the place from which it looks for its next `/`. A star
        // never leaves its name, and the earliest place of a `**/` leaves the
        // most to the ones after it. So no older place has to be tried again.
        let mut after_a_star = None;
        let mut after_folders = None;
        loop {
            let left = &path[at..];
            let step = match tokens.get(token) {
                None if left.is_empty() => return true,
                None => None,
                Some(Token::Text(text)) => left.starts_with(text).then_some(text.len()),
                Some(Token::AnyByte) => left.first().filter(|byte| **byte != b'/').map(|_| 1),
                Some(Token::OneOf(set)) => left.first().filter(|byte| set.holds(**byte)).map(|_| 1),
                Some(Token::Star) => {
                    after_a_star = Some((token + 1, at));
                    Some(0)
                }
                Some(Token::AtAnyDepth) => {
                    after_folders = Some((token + 1, at));
                    Some(0)
                }
                Some(Token::AnyFolders) if left.first() == Some(&b'/') => {
                    after_a_star = None;
                    after_folders = Some((token + 1, at + 1));
                    Some(1)
                }
                Some(Token::AllBelow) if left.first() == Some(&b'/') => return true,
                Some(Token::AnyFolders | Token::AllBelow) => None,
            };
            if let Some(step) = step {
                token += 1;
                at += step;
                continue;
            }
            if let Some((next, taken)) = after_a_star
                && path.get(taken).is_some_and(|byte| *byte != b'/')
            {
                after_a_star = Some((next, taken + 1));
                (token, at) = (next, taken + 1);
                continue;
            }
            after_a_star = None;
            let Some((next, from)) = after_folders else {
                return false;
            };
            let Some(folder) = path[from..].iter().position(|byte| *byte == b'/') else {
                return false;
            };
            after_folders = Some((next, from + folder + 1));
            (token, at) = (next, from + folder + 1);
        }
    }
}

fn push_text(tokens: &mut Vec<Token>, text: &mut Vec<u8>) {
    if !text.is_empty() {
        tokens.push(Token::Text(std::mem::take(text).into()));
    }
}

/// The class whose `[` was read.
fn class(rest: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<ByteSet, String> {
    let is_negated = rest.next_if(|sign| matches!(sign, '!' | '^')).is_some();
    let mut ranges: Vec<(char, char)> = Vec::new();
    let mut is_a_range = false;
    loop {
        let sign = rest.next().ok_or("a `[` has no `]`")?;
        match sign {
            ']' if !ranges.is_empty() => break,
            '-' if !ranges.is_empty() && !is_a_range => is_a_range = true,
            sign => match ranges.last_mut().filter(|_| is_a_range) {
                Some((from, _)) if *from > sign => {
                    return Err(format!("the range `{from}-{sign}` is empty"));
                }
                Some((_, to)) => {
                    *to = sign;
                    is_a_range = false;
                }
                None => ranges.push((sign, sign)),
            },
        }
    }
    if is_a_range {
        ranges.push(('-', '-'));
    }
    let mut set = ByteSet::default();
    for (from, to) in ranges {
        let (mut first, mut last) = ([0; 4], [0; 4]);
        let first = from.encode_utf8(&mut first).as_bytes();
        let last = to.encode_utf8(&mut last).as_bytes();
        for byte in first.iter().chain(last) {
            set.add(*byte, *byte);
        }
        if from != to {
            // The crate writes the bytes of both characters around the `-`. So
            // for characters of more bytes, the range goes from the last byte of
            // one to the first byte of the other.
            set.add(first[first.len() - 1], last[0]);
        }
    }
    if is_negated {
        set.0.iter_mut().for_each(|bits| *bits = !*bits);
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A rule of few letters and many wildcards, as a glob, or what is below
    /// one.
    fn glob() -> impl Strategy<Value = String> {
        let part = proptest::sample::select(vec![
            "a",
            "b",
            "ab",
            "\u{e9}",
            "*",
            "**",
            "?",
            "[ab]",
            "[!a]",
            "[a-c]",
            "[!\u{e9}]",
            "\\*",
            ".",
        ]);
        let name = proptest::collection::vec(part, 1..5).prop_map(|parts| parts.concat());
        let ends = (any::<bool>(), any::<bool>());
        (proptest::collection::vec(name, 1..5), ends).prop_filter_map(
            "a rule that names something",
            |(names, (at_any_depth, below))| {
                let rule = names.join("/");
                let glob = crate::rule_glob::glob_of(&rule, &str::to_string).ok()?.glob;
                let start = if at_any_depth { "**/" } else { "" };
                let end = if below { "/**" } else { "" };
                let glob = format!("{start}{glob}{end}");
                // On Windows the crate takes the `\` after a `**` for the end of a folder,
                // so `**\*` names everything there. Here it is a name that ends with a star,
                // as for git.
                (!cfg!(windows) || !glob.contains(r"**\")).then_some(glob)
            },
        )
    }

    fn path() -> impl Strategy<Value = String> {
        let part = proptest::sample::select(vec!["a", "b", "c", "ab", "\u{e9}", "*", "."]);
        let name = proptest::collection::vec(part, 1..5).prop_map(|parts| parts.concat());
        proptest::collection::vec(name, 1..6).prop_map(|names| names.join("/"))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        /// The marks of the rules in the state database hold the text of the
        /// globs, so a glob keeps the meaning that it has in the crate.
        #[test]
        fn a_glob_names_what_it_names_in_the_crate(
            glob in glob(),
            paths in proptest::collection::vec(path(), 8),
        ) {
            let of_the_crate = globset::GlobBuilder::new(&glob)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .expect("a glob of the crate")
                .compile_matcher();
            let pattern = RulePattern::new(&glob).expect("a glob");
            let can_be = |set: Option<ByteSet>, byte: Option<u8>| {
                set.zip(byte).is_none_or(|(set, byte)| set.holds(byte))
            };
            for path in &paths {
                prop_assert_eq!(
                    pattern.names(path), of_the_crate.is_match(path),
                    "{:?} and {:?}: {:?}", glob, path, pattern
                );
                let is_refused_by_an_end = !can_be(pattern.first_bytes(), path.bytes().next())
                    || !can_be(pattern.last_bytes(), path.bytes().next_back());
                prop_assert!(
                    !(pattern.names(path) && is_refused_by_an_end),
                    "{:?} and {:?}: {:?}", glob, path, pattern
                );
            }
        }
    }

    /// Many stars against a name that nearly matches: the time grows with the
    /// two lengths, and does not double with each star.
    #[test]
    fn a_rule_with_many_stars_ends() {
        let pattern = RulePattern::new(&format!("**/{}b", "*a".repeat(60))).expect("a glob");
        let name = "a".repeat(250);
        let path = [name.as_str(); 16].join("/");
        assert!(!pattern.names(&path));
        assert!(pattern.names(&format!("{path}b")));
    }
}
