//! The licences that Vapor takes a crate under, and the files of the
//! crate's source that hold their texts.

use std::fmt;
use std::fs;
use std::path::Path;

/// A licence that a crate can give and that Vapor accepts.
pub struct Licence {
    /// The SPDX id.
    pub id: &'static str,
    /// What follows `LICENSE-` in the name of a file that holds this
    /// licence alone, in capitals.
    file_keys: &'static [&'static str],
    /// A phrase of the licence text. A text without it is not this
    /// licence.
    marker: &'static str,
}

/// The licences that Vapor accepts, in the order of choice: in an `OR`,
/// the first one that a crate offers is the one that Vapor takes. The
/// ids are the allow list of `deny.toml`.
pub const LICENCES: &[Licence] = &[
    Licence {
        id: "MIT",
        file_keys: &["MIT"],
        marker: "Permission is hereby granted, free of charge",
    },
    Licence {
        id: "Apache-2.0",
        file_keys: &["APACHE", "APACHE2", "APACHE-2.0"],
        marker: "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION",
    },
    Licence {
        id: "ISC",
        file_keys: &["ISC"],
        marker: "Permission to use, copy, modify",
    },
    Licence {
        id: "BSD-3-Clause",
        file_keys: &["BSD", "BSD-3-CLAUSE"],
        marker: "Redistribution and use in source and binary forms",
    },
    Licence {
        id: "Zlib",
        file_keys: &["ZLIB"],
        marker: "Permission is granted to anyone to use this software for any purpose",
    },
    Licence {
        id: "Unicode-3.0",
        file_keys: &["UNICODE"],
        marker: "UNICODE LICENSE V3",
    },
    Licence {
        id: "CDLA-Permissive-2.0",
        file_keys: &["CDLA", "CDLA-PERMISSIVE-2.0"],
        marker: "Community Data License Agreement - Permissive",
    },
    Licence {
        id: "CC0-1.0",
        file_keys: &["CC0"],
        marker: "CC0 1.0 Universal",
    },
    Licence {
        id: "GPL-3.0-only",
        file_keys: &["GPL", "GPL-3.0"],
        marker: "GNU GENERAL PUBLIC LICENSE Version 3",
    },
];

/// Why a licence field gives no licence.
#[derive(Debug, PartialEq, Eq)]
pub enum ChoiceError {
    /// The field is not an SPDX expression.
    Unreadable(String),
    /// Each way that the field offers needs a licence that Vapor does
    /// not accept.
    NotAccepted,
}

/// Reads a licence field, an SPDX expression in which `/` is an old
/// spelling of `OR`, and returns the indexes in [`LICENCES`] of the
/// licences that Vapor takes the crate under, in that order. Of the
/// ways that an `OR` offers, the one whose last licence comes first in
/// the order wins, then the one with fewer licences. A licence with an
/// exception (`WITH`) is not accepted. An id matches in any case, as
/// SPDX asks.
pub fn choose(field: &str) -> Result<Vec<usize>, ChoiceError> {
    let spaced = field
        .replace('(', " ( ")
        .replace(')', " ) ")
        .replace('/', " / ");
    let mut parser = Parser {
        tokens: spaced.split_whitespace().map(Token::of).collect(),
        at: 0,
    };
    if parser.tokens.is_empty() {
        return Err(ChoiceError::Unreadable("it is empty".into()));
    }
    let chosen = parser.or().map_err(ChoiceError::Unreadable)?;
    if let Some(token) = parser.tokens.get(parser.at) {
        return Err(ChoiceError::Unreadable(format!(
            "{token} comes after the end of the expression"
        )));
    }
    chosen.ok_or(ChoiceError::NotAccepted)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Open,
    Close,
    Or,
    And,
    With,
    Id(String),
}

impl Token {
    fn of(word: &str) -> Self {
        match word {
            "(" => Self::Open,
            ")" => Self::Close,
            "OR" | "or" | "/" => Self::Or,
            "AND" | "and" => Self::And,
            "WITH" | "with" => Self::With,
            id => Self::Id(id.to_string()),
        }
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open => f.write_str("`(`"),
            Self::Close => f.write_str("`)`"),
            Self::Or => f.write_str("`OR`"),
            Self::And => f.write_str("`AND`"),
            Self::With => f.write_str("`WITH`"),
            Self::Id(id) => write!(f, "`{id}`"),
        }
    }
}

/// `or := and (OR and)*`, `and := term (AND term)*`,
/// `term := ( or ) | id [WITH id]`. Each rule gives the licences that it
/// needs, or `None` when Vapor accepts none of its ways.
struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

type Chosen = Option<Vec<usize>>;

impl Parser {
    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token
    }

    fn next_is(&self, token: &Token) -> bool {
        self.tokens.get(self.at) == Some(token)
    }

    fn or(&mut self) -> Result<Chosen, String> {
        let mut best = self.and()?;
        while self.next_is(&Token::Or) {
            self.at += 1;
            let other = self.and()?;
            best = match (best, other) {
                (Some(one), Some(other)) => Some(if cost(&other) < cost(&one) {
                    other
                } else {
                    one
                }),
                (one, other) => one.or(other),
            };
        }
        Ok(best)
    }

    fn and(&mut self) -> Result<Chosen, String> {
        let mut all = self.term()?;
        while self.next_is(&Token::And) {
            self.at += 1;
            let other = self.term()?;
            all = match (all, other) {
                (Some(mut all), Some(other)) => {
                    all.extend(other);
                    all.sort_unstable();
                    all.dedup();
                    Some(all)
                }
                _ => None,
            };
        }
        Ok(all)
    }

    fn term(&mut self) -> Result<Chosen, String> {
        match self.next() {
            Some(Token::Open) => {
                let inner = self.or()?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    _ => Err("a bracket is not closed".into()),
                }
            }
            Some(Token::Id(id)) => {
                if self.next_is(&Token::With) {
                    self.at += 1;
                    return match self.next() {
                        Some(Token::Id(_)) => Ok(None),
                        _ => Err(format!("`{id} WITH` names no exception")),
                    };
                }
                Ok(LICENCES
                    .iter()
                    .position(|licence| licence.id.eq_ignore_ascii_case(&id))
                    .map(|index| vec![index]))
            }
            Some(token) => Err(format!("{token} stands where a licence must be")),
            None => Err("it ends where a licence must be".into()),
        }
    }
}

/// The licences of one way, in order. A way whose last licence comes
/// first in the order costs less, then a way with fewer licences.
fn cost(way: &[usize]) -> (usize, usize) {
    (way.last().copied().unwrap_or(0), way.len())
}

/// Why the source of a crate gives no notice.
#[derive(Debug)]
pub enum TextError {
    /// The source holds no licence file at its top.
    NoLicenceFile,
    NotUtf8(String),
    /// The files that hold the licences do not have the text of one of
    /// them.
    NoText {
        licence: &'static str,
        files: String,
    },
    Io {
        file: String,
        error: std::io::Error,
    },
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLicenceFile => f.write_str("its source holds no licence file"),
            Self::NotUtf8(file) => write!(f, "{file} is not UTF-8"),
            Self::NoText { licence, files } => {
                write!(f, "the text of {licence} is not in {files}")
            }
            Self::Io { file, error } => write!(f, "cannot read {file}: {error}"),
        }
    }
}

/// The notice of a crate whose source is `folder` and that Vapor takes
/// under the licences `chosen` (indexes in [`LICENCES`]): the text of
/// each licence, then each `NOTICE` and `COPYRIGHT` file.
///
/// A file named for a licence holds its text (`LICENSE-MIT`). When a
/// licence has no such file, each licence file of the crate goes in. The
/// texts must hold a phrase of each licence.
pub fn notice_text(folder: &Path, chosen: &[usize]) -> Result<String, TextError> {
    let mut texts = Vec::new();
    let mut notices = Vec::new();
    let entries = fs::read_dir(folder).map_err(|error| TextError::Io {
        file: folder.display().to_string(),
        error,
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| TextError::Io {
            file: folder.display().to_string(),
            error,
        })?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !entry.path().is_file() {
            continue;
        }
        if lower.starts_with("notice") || lower.starts_with("copyright") {
            notices.push(name);
        } else if ["license", "licence", "copying", "unlicense"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        {
            texts.push(name);
        }
    }
    if texts.is_empty() {
        return Err(TextError::NoLicenceFile);
    }
    texts.sort();
    notices.sort();

    let named: Vec<Option<&String>> = chosen
        .iter()
        .map(|&index| {
            texts
                .iter()
                .find(|name| holds_alone(name, &LICENCES[index]))
        })
        .collect();
    let mut files: Vec<String> = if named.iter().all(Option::is_some) {
        named.into_iter().flatten().cloned().collect()
    } else {
        texts
    };
    files.dedup();

    let mut parts = Vec::new();
    for name in &files {
        parts.push((name.clone(), read(folder, name)?));
    }
    let words = parts
        .iter()
        .flat_map(|(_, text)| text.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    for &index in chosen {
        let licence = &LICENCES[index];
        if !words.contains(licence.marker) {
            return Err(TextError::NoText {
                licence: licence.id,
                files: files.join(", "),
            });
        }
    }
    for name in &notices {
        parts.push((name.clone(), read(folder, name)?));
    }

    Ok(if parts.len() == 1 {
        parts.remove(0).1
    } else {
        parts
            .into_iter()
            .map(|(name, text)| format!("[{name}]\n{text}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    })
}

/// A file named for one licence: `LICENSE-<key>`, also with `.md` or
/// `.txt`.
fn holds_alone(name: &str, licence: &Licence) -> bool {
    let upper = name.to_ascii_uppercase();
    let Some(key) = upper
        .strip_prefix("LICENSE-")
        .or_else(|| upper.strip_prefix("LICENCE-"))
    else {
        return false;
    };
    let key = key
        .strip_suffix(".MD")
        .or_else(|| key.strip_suffix(".TXT"))
        .unwrap_or(key);
    licence.file_keys.contains(&key)
}

/// A file of the source, with LF at the end of each line, no white
/// space at the end of a line, and no empty line at its start or end.
fn read(folder: &Path, name: &str) -> Result<String, TextError> {
    let bytes = fs::read(folder.join(name)).map_err(|error| TextError::Io {
        file: name.to_string(),
        error,
    })?;
    let text = String::from_utf8(bytes).map_err(|_| TextError::NotUtf8(name.to_string()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    Ok(lines.join("\n").trim_matches('\n').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(field: &str) -> Result<Vec<&'static str>, ChoiceError> {
        choose(field).map(|chosen| chosen.iter().map(|&index| LICENCES[index].id).collect())
    }

    #[test]
    fn an_or_gives_the_first_licence_of_the_order_that_it_offers() {
        let cases: &[(&str, &[&str])] = &[
            ("MIT", &["MIT"]),
            ("MIT OR Apache-2.0", &["MIT"]),
            ("Apache-2.0 OR MIT", &["MIT"]),
            ("MIT/Apache-2.0", &["MIT"]),
            ("Unlicense OR MIT", &["MIT"]),
            ("Unlicense/MIT", &["MIT"]),
            ("Apache-2.0 OR ISC OR MIT", &["MIT"]),
            ("Zlib OR Apache-2.0 OR MIT", &["MIT"]),
            ("0BSD OR MIT OR Apache-2.0", &["MIT"]),
            ("Apache-2.0 OR ISC", &["Apache-2.0"]),
            (
                "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
                &["MIT"],
            ),
            (
                "Apache-2.0 WITH LLVM-exception OR Apache-2.0",
                &["Apache-2.0"],
            ),
            ("Apache-2.0 AND ISC", &["Apache-2.0", "ISC"]),
            ("ISC AND Apache-2.0", &["Apache-2.0", "ISC"]),
            (
                "(MIT OR Apache-2.0) AND Unicode-3.0",
                &["MIT", "Unicode-3.0"],
            ),
            (
                "Unicode-3.0 AND (Apache-2.0 OR MIT)",
                &["MIT", "Unicode-3.0"],
            ),
            // Two licences that come early cost less than one that comes
            // late.
            ("(MIT AND ISC) OR Zlib", &["MIT", "ISC"]),
            ("Zlib OR (MIT AND ISC)", &["MIT", "ISC"]),
            // With the same last licence, the way with fewer wins.
            ("(MIT AND ISC) OR ISC", &["ISC"]),
            ("mit or apache-2.0", &["MIT"]),
        ];
        for (field, expected) in cases {
            assert_eq!(ids(field).as_deref(), Ok(*expected), "{field}");
        }
    }

    #[test]
    fn a_field_with_no_accepted_way_or_no_sense_gives_no_licence() {
        for field in [
            "Unlicense",
            "Apache-2.0 WITH LLVM-exception",
            "MIT AND Unlicense",
        ] {
            assert_eq!(ids(field), Err(ChoiceError::NotAccepted), "{field}");
        }
        for field in [
            "",
            "MIT OR",
            "(MIT",
            "MIT)",
            "MIT Apache-2.0",
            "OR MIT",
            "MIT WITH",
        ] {
            assert!(
                matches!(ids(field), Err(ChoiceError::Unreadable(_))),
                "{field}: {:?}",
                ids(field)
            );
        }
    }

    const MIT: &str = "MIT License\n\nCopyright (c) 2020 A. Person\n\nPermission is hereby granted, free of charge, to any person";
    const APACHE: &str = "Apache License\nVersion 2.0, January 2004\n\nTERMS AND CONDITIONS FOR USE, REPRODUCTION, AND\nDISTRIBUTION";
    const ISC: &str =
        "Copyright 2015 B. Person\n\nPermission to use, copy, modify, and/or distribute";

    fn source(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (name, text) in files {
            fs::write(folder.path().join(name), text).unwrap();
        }
        fs::create_dir(folder.path().join("src")).unwrap();
        fs::write(folder.path().join("Cargo.toml"), "[package]").unwrap();
        folder
    }

    fn index(id: &str) -> usize {
        LICENCES
            .iter()
            .position(|licence| licence.id == id)
            .unwrap()
    }

    #[test]
    fn the_file_named_for_the_chosen_licence_is_the_notice() {
        let folder = source(&[
            ("LICENSE-MIT", MIT.as_bytes()),
            ("LICENSE-APACHE", APACHE.as_bytes()),
            ("README.md", b"not a licence"),
        ]);
        assert_eq!(notice_text(folder.path(), &[index("MIT")]).unwrap(), MIT);

        let folder = source(&[
            ("LICENSE", b"This crate is under MIT or Apache-2.0."),
            ("LICENSE-APACHE.md", APACHE.as_bytes()),
            ("LICENSE-MIT.md", MIT.as_bytes()),
        ]);
        assert_eq!(notice_text(folder.path(), &[index("MIT")]).unwrap(), MIT);
    }

    #[test]
    fn the_one_licence_file_of_a_crate_with_one_licence_is_the_notice() {
        let folder = source(&[("LICENSE.txt", ISC.as_bytes())]);
        assert_eq!(notice_text(folder.path(), &[index("ISC")]).unwrap(), ISC);
    }

    #[test]
    fn with_no_file_for_each_licence_every_licence_file_goes_in() {
        let folder = source(&[
            ("LICENSE", b"See LICENSE-BoringSSL and LICENSE-other-bits."),
            ("LICENSE-BoringSSL", APACHE.as_bytes()),
            ("LICENSE-other-bits", ISC.as_bytes()),
        ]);
        let text = notice_text(folder.path(), &[index("Apache-2.0"), index("ISC")]).unwrap();
        assert_eq!(
            text,
            format!(
                "[LICENSE]\nSee LICENSE-BoringSSL and LICENSE-other-bits.\n\n\
                 [LICENSE-BoringSSL]\n{APACHE}\n\n[LICENSE-other-bits]\n{ISC}"
            )
        );
    }

    #[test]
    fn a_notice_and_a_copyright_file_go_in_after_the_licence() {
        let folder = source(&[
            ("LICENSE-MIT", MIT.as_bytes()),
            ("NOTICE", b"Parts are by C. Person."),
            ("COPYRIGHT", b"Copyrights are kept by the authors."),
        ]);
        assert_eq!(
            notice_text(folder.path(), &[index("MIT")]).unwrap(),
            format!(
                "[LICENSE-MIT]\n{MIT}\n\n[COPYRIGHT]\nCopyrights are kept by the authors.\n\n\
                 [NOTICE]\nParts are by C. Person."
            )
        );
    }

    #[test]
    fn a_source_with_no_licence_file_or_no_licence_text_gives_no_notice() {
        let folder = source(&[("README.md", b"MIT")]);
        assert!(matches!(
            notice_text(folder.path(), &[index("MIT")]),
            Err(TextError::NoLicenceFile)
        ));

        // A file named for Apache-2.0 that holds only the short header
        // of the licence, not its terms.
        let folder = source(&[(
            "LICENSE-APACHE",
            b"Licensed under the Apache License, Version 2.0.",
        )]);
        let error = notice_text(folder.path(), &[index("Apache-2.0")]).unwrap_err();
        assert!(
            matches!(&error, TextError::NoText { licence: "Apache-2.0", files } if files == "LICENSE-APACHE"),
            "{error}"
        );

        let folder = source(&[("LICENSE", b"\xff\xfe not UTF-8")]);
        assert!(matches!(
            notice_text(folder.path(), &[index("MIT")]),
            Err(TextError::NotUtf8(name)) if name == "LICENSE"
        ));
    }

    #[test]
    fn line_ends_and_white_space_at_the_ends_do_not_change_a_text() {
        let windows = format!("\u{feff}\r\n{}  \r\n\r\n", MIT.replace('\n', "\r\n"));
        let folder = source(&[("LICENSE-MIT", windows.as_bytes())]);
        assert_eq!(notice_text(folder.path(), &[index("MIT")]).unwrap(), MIT);
    }
}
