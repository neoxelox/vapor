//! A rule of an ignore file, written as a glob of the `globset` crate.
//!
//! The rules mean what they mean in git. The crate reads most signs as git
//! does, and three things in another way: it takes `{a,b}` for a choice,
//! where git has plain characters; it knows no `\` and no `[:space:]`
//! inside a class; and it lets a class match a `/`. Without this, a file
//! that a rule hides in git could go to the cloud.

/// The glob for `pattern`, which has no `!` and no `/` at its ends. A NUL
/// in it stands for a byte that is not UTF-8. An error for a pattern that
/// names nothing in git either.
pub(crate) fn glob_of(pattern: &str) -> Result<String, String> {
    let mut glob = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(sign) = take_sign(&mut rest) {
        match sign {
            '\\' => match take_sign(&mut rest) {
                Some('/') => glob.push('/'),
                Some(plain) => glob.extend(['\\', plain]),
                None => return Err("nothing follows the `\\` at its end".to_string()),
            },
            '{' | '}' => glob.extend(['\\', sign]),
            // Three stars are two in git.
            '*' => {
                let after = rest.trim_start_matches('*');
                glob.push_str(if after == rest { "*" } else { "**" });
                rest = after;
            }
            '[' => glob.push_str(&class(&mut rest)?),
            plain => glob.push(plain),
        }
    }
    Ok(glob)
}

fn take_sign(rest: &mut &str) -> Option<char> {
    let sign = rest.chars().next()?;
    *rest = &rest[sign.len_utf8()..];
    Some(sign)
}

/// The signs that a class of the crate reads in a way of its own, or that
/// a class of git never matches (`/`). In the order of their codes.
const SIGNS_OF_A_CLASS: [char; 5] = ['!', '-', '/', ']', '^'];

/// The class at the start of `rest`, after its `[`. Takes it off `rest`.
fn class(rest: &mut &str) -> Result<String, String> {
    let next = |rest: &mut &str| take_sign(rest).ok_or("a `[` has no `]`");
    let negated = rest.starts_with(['!', '^']);
    if negated {
        take_sign(rest);
    }
    let mut ranges: Vec<(char, char)> = Vec::new();
    // What a `-` makes a range from.
    let mut start = None;
    let mut is_first = true;
    loop {
        let sign = next(rest)?;
        if sign == ']' && !is_first {
            break;
        }
        is_first = false;
        start = match (sign, start) {
            ('\\', _) => {
                let plain = next(rest)?;
                ranges.push((plain, plain));
                Some(plain)
            }
            ('-', Some(from)) if !rest.starts_with(']') => {
                let mut to = next(rest)?;
                if to == '\\' {
                    to = next(rest)?;
                }
                // A byte that is not UTF-8 comes after every ASCII letter,
                // so a range to it holds all that follows `from`, and a
                // range from it holds nothing.
                match (from, to) {
                    ('\0', _) => {}
                    (_, '\0') => ranges.push((from, char::MAX)),
                    _ => ranges.push((from, to)),
                }
                None
            }
            ('[', _) if rest.starts_with(':') => {
                let end = rest.find(']').ok_or("a `[` has no `]`")?;
                match rest[1..end].strip_suffix(':') {
                    Some(name) => {
                        let is_in = named_class(name)
                            .ok_or_else(|| format!("git knows no class `[:{name}:]`"))?;
                        let members = (0..=0x7F).filter(is_in).map(char::from);
                        ranges.extend(members.map(|member| (member, member)));
                        *rest = &rest[end + 1..];
                        None
                    }
                    None => {
                        ranges.push(('[', '['));
                        Some('[')
                    }
                }
            }
            (plain, _) => {
                ranges.push((plain, plain));
                Some(plain)
            }
        };
    }

    let mut plain = String::new();
    let mut signs = std::collections::BTreeSet::new();
    for (mut from, to) in ranges {
        for sign in SIGNS_OF_A_CLASS {
            if (from..=to).contains(&sign) {
                push_range(&mut plain, from, char::from(sign as u8 - 1));
                signs.insert(sign);
                from = char::from(sign as u8 + 1);
            }
        }
        push_range(&mut plain, from, to);
    }
    if negated {
        signs.insert('/');
    } else {
        signs.remove(&'/');
    }
    if plain.is_empty() && signs.is_empty() {
        return Err("a class in it matches nothing".to_string());
    }

    // Each sign stands where the crate takes it for itself: a `]` first, a
    // `-` last, and no `!` or `^` first.
    let mut class = String::from(if negated { "[!" } else { "[" });
    if signs.contains(&']') {
        class.push(']');
    }
    class.push_str(&plain);
    if class == "[" && !signs.contains(&'-') {
        // No name holds a NUL.
        class.push('\0');
    } else if class == "[" {
        class.push('-');
    }
    class.extend(signs.iter().filter(|sign| matches!(sign, '!' | '/' | '^')));
    if signs.contains(&'-') {
        class.push('-');
    }
    class.push(']');
    Ok(class)
}

/// Adds the characters from `from` to `to` to the text of a class; none
/// when `to` is before `from`, as in git.
fn push_range(class: &mut String, from: char, to: char) {
    if from <= to {
        class.push(from);
    }
    if from < to {
        class.extend(['-', to]);
    }
}

/// The members of `[:name:]`: ASCII only, as in git.
fn named_class(name: &str) -> Option<fn(&u8) -> bool> {
    Some(match name {
        "alnum" => u8::is_ascii_alphanumeric,
        "alpha" => u8::is_ascii_alphabetic,
        "blank" => |byte| matches!(byte, b' ' | b'\t'),
        "cntrl" => u8::is_ascii_control,
        "digit" => u8::is_ascii_digit,
        "graph" => u8::is_ascii_graphic,
        "lower" => u8::is_ascii_lowercase,
        "print" => |byte| matches!(byte, b' '..=b'~'),
        "punct" => u8::is_ascii_punctuation,
        "space" => |byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'),
        "upper" => u8::is_ascii_uppercase,
        "xdigit" => u8::is_ascii_hexdigit,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, name: &str) -> bool {
        glob_of(pattern).is_ok_and(|glob| {
            globset::GlobBuilder::new(&glob)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .unwrap_or_else(|error| panic!("{pattern} gives {glob:?}: {error}"))
                .compile_matcher()
                .is_match(name)
        })
    }

    /// Each answer here is the one of `git check-ignore`.
    #[test]
    fn a_rule_means_what_it_means_in_git() {
        let table: &[(&str, &[&str], &[&str])] = &[
            // Plain characters.
            ("{a,b}.txt", &["{a,b}.txt"], &["a.txt", "b.txt"]),
            ("{{name}}/.env", &["{{name}}/.env"], &["name/.env"]),
            ("a}", &["a}"], &["a"]),
            ("a{", &["a{"], &["a"]),
            ("\\{a\\}", &["{a}"], &["a"]),
            ("\\a\\*", &["a*"], &["ab", "\\a*"]),
            ("a]", &["a]"], &["a"]),
            // Stars.
            ("a***", &["a", "abc"], &["b"]),
            ("a/***/b", &["a/b", "a/x/y/b"], &["ab"]),
            ("a**b", &["ab", "axb"], &["a/b"]),
            // Classes.
            ("[!a]", &["b", "!"], &["a", "/"]),
            ("[^a]", &["b", "^"], &["a", "/"]),
            ("x[^a]y", &["xby"], &["xay", "x/y"]),
            ("x[+-9]y", &["x+y", "x.y", "x0y"], &["x/y"]),
            ("[]a]", &["]", "a"], &["b"]),
            ("[^]a]", &["b"], &["]", "a"]),
            ("[a\\]]", &["a", "]"], &["\\", "b"]),
            ("[a\\-c]", &["a", "-", "c"], &["b", "\\"]),
            ("[a-]", &["a", "-"], &["b"]),
            ("x[--0]y", &["x-y", "x.y", "x0y"], &["x/y", "x1y"]),
            ("[[-a]", &["[", "]", "^", "a"], &["b", "-"]),
            ("[\\!]", &["!"], &["a", "\\"]),
            ("[\\^\\!]", &["!", "^"], &["a", "\\"]),
            ("[\\!-]", &["!", "-"], &["a"]),
            ("[z-ab]", &["b", "z"], &["a", "-"]),
            ("[z-a]", &["z"], &["a", "-"]),
            ("[!z-a]", &["a", "b"], &["/"]),
            ("a[[:space:]]b", &["a b", "a\tb"], &["ab", "a:b", "asb"]),
            ("[[:digit:]x]", &["7", "x"], &["d", ":", "["]),
            ("[^[:alnum:]]", &["-", "_"], &["a", "7", "/"]),
            ("[[:punct:]]", &["!", "-", "]", "^"], &["/", "a"]),
            ("[[:a]", &["[", ":", "a"], &["b"]),
            // Bytes: an `é` has two.
            ("caf?", &["cafe"], &["caf\u{e9}"]),
            ("caf??", &["caf\u{e9}"], &["cafe"]),
            ("caf[!x]", &["cafe"], &["caf\u{e9}"]),
            ("caf[!x][!x]", &["caf\u{e9}"], &["cafe"]),
            // Rules that name nothing.
            ("[a", &[], &["[a", "a"]),
            ("a\\", &[], &["a", "a\\"]),
            ("x[/]y", &[], &["x/y", "xy"]),
            ("[[:word:]]", &[], &["w", ":", "["]),
        ];
        for (pattern, named, not_named) in table {
            for name in *named {
                assert!(matches(pattern, name), "{pattern} names {name:?}");
            }
            for name in *not_named {
                assert!(!matches(pattern, name), "{pattern} does not name {name:?}");
            }
        }
    }
}
