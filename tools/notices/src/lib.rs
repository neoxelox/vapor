//! Writes the licence notices of the Rust crates that a program links.
//!
//! `cargo tree` gives the crates of the normal dependencies of the
//! program and the licence field of each one, and the source of each
//! crate under the cargo home gives its licence files. Both work offline
//! with the crates of one platform: what its build fetched.

mod licence;

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use licence::{ChoiceError, LICENCES, TextError};

/// A crate of crates.io that a program links.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Crate {
    pub name: String,
    pub version: String,
    /// The licence field of its manifest, as `cargo tree` gives it.
    pub field: String,
}

impl fmt::Display for Crate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name, self.version)
    }
}

#[derive(Debug)]
pub enum NoticeError {
    Spawn(std::io::Error),
    Cargo {
        status: String,
        stderr: String,
    },
    CargoNotUtf8,
    CargoLine(String),
    /// A crate that is neither of the workspace nor of crates.io.
    OtherSource(String),
    NoLicenceField(Crate),
    Unreadable {
        krate: Crate,
        reason: String,
    },
    NotAccepted(Crate),
    NoCargoHome,
    NoSource {
        krate: Crate,
        searched: PathBuf,
    },
    Text {
        krate: Crate,
        error: TextError,
    },
}

impl fmt::Display for NoticeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "could not start cargo: {error}"),
            Self::Cargo { status, stderr } => write!(f, "cargo failed ({status}): {stderr}"),
            Self::CargoNotUtf8 => f.write_str("cargo wrote text that is not UTF-8"),
            Self::CargoLine(line) => write!(f, "cannot read this answer of cargo: {line}"),
            Self::OtherSource(package) => write!(
                f,
                "{package} is neither a crate of the workspace nor a crate of crates.io"
            ),
            Self::NoLicenceField(krate) => write!(f, "{krate} has no licence field"),
            Self::Unreadable { krate, reason } => write!(
                f,
                "{krate}: cannot read the licence field `{}`: {reason}",
                krate.field
            ),
            Self::NotAccepted(krate) => write!(
                f,
                "{krate} gives `{}`, and Vapor accepts none of it: the accepted licences are the allow list of deny.toml",
                krate.field
            ),
            Self::NoCargoHome => f.write_str("found no cargo home: set CARGO_HOME or HOME"),
            Self::NoSource { krate, searched } => write!(
                f,
                "found no source of {krate} under {}: build the program first, which fetches it",
                searched.display()
            ),
            Self::Text { krate, error } => write!(f, "{krate}: {error}"),
        }
    }
}

impl std::error::Error for NoticeError {}

/// What to write the notices for.
pub struct Request<'a> {
    /// The `Cargo.toml` of the workspace.
    pub manifest: &'a Path,
    /// The platform of the build. `None` is the host.
    pub target: Option<&'a str>,
    /// The packages of the programs.
    pub packages: &'a [String],
}

/// The notices of the crates of crates.io that the packages link, for
/// the target, as one text.
pub fn write_notices(request: &Request<'_>) -> Result<String, NoticeError> {
    let crates = linked_crates(request)?;
    let home = cargo_home().ok_or(NoticeError::NoCargoHome)?;
    let mut entries = Vec::with_capacity(crates.len());
    for krate in crates {
        let folder = source_folder(&home, &krate)?;
        let chosen = licence::choose(&krate.field).map_err(|error| match error {
            ChoiceError::Unreadable(reason) => NoticeError::Unreadable {
                krate: krate.clone(),
                reason,
            },
            ChoiceError::NotAccepted => NoticeError::NotAccepted(krate.clone()),
        })?;
        let text = licence::notice_text(&folder, &chosen).map_err(|error| NoticeError::Text {
            krate: krate.clone(),
            error,
        })?;
        entries.push(Entry {
            krate,
            chosen,
            text,
        });
    }
    Ok(render(entries))
}

/// The crates of crates.io in the normal dependencies of the packages:
/// what their programs link. A build dependency runs at the build and
/// is not in the program. A proc-macro is in: its code is part of the
/// program.
///
/// Neither command fetches or reads a crate that the build of the
/// packages did not fetch: `cargo tree --workspace` and `cargo metadata`
/// do, so the tool uses neither.
fn linked_crates(request: &Request<'_>) -> Result<Vec<Crate>, NoticeError> {
    let root = cargo(
        request.manifest,
        &["locate-project", "--workspace", "--message-format", "plain"],
    )?;
    let root = Path::new(root.trim())
        .parent()
        .ok_or_else(|| NoticeError::CargoLine(root.clone()))?
        .to_path_buf();
    let mut args = vec![
        "tree",
        "--locked",
        "--offline",
        "--edges",
        "normal",
        "--prefix",
        "none",
        "--format",
        "{p}|{l}|",
    ];
    if let Some(target) = request.target {
        args.extend(["--target", target]);
    }
    for package in request.packages {
        args.extend(["--package", package.as_str()]);
    }
    parse_tree(&cargo(request.manifest, &args)?, &root)
}

fn cargo(manifest: &Path, args: &[&str]) -> Result<String, NoticeError> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(args)
        .arg("--manifest-path")
        .arg(manifest)
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .map_err(NoticeError::Spawn)?;
    if !output.status.success() {
        return Err(NoticeError::Cargo {
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    String::from_utf8(output.stdout).map_err(|_| NoticeError::CargoNotUtf8)
}

/// Reads the lines of `cargo tree --format '{p}|{l}|'`. A line is
/// `<name> v<version>[ (proc-macro)][ (<path>)]|<licence field>|`, then
/// ` (*)` when the crate was shown already. A crate with a path inside
/// the workspace `root` is Vapor's own.
fn parse_tree(output: &str, root: &Path) -> Result<Vec<Crate>, NoticeError> {
    let mut crates = BTreeMap::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let mut parts = line.rsplitn(3, '|');
        let (Some(_), Some(field), Some(package)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(NoticeError::CargoLine(line.to_string()));
        };
        let Some((name, rest)) = package.split_once(" v") else {
            return Err(NoticeError::CargoLine(line.to_string()));
        };
        let (version, marks) = rest.split_once(' ').unwrap_or((rest, ""));
        let source = marks.replace("(proc-macro)", "");
        let source = source.trim();
        if !source.is_empty() {
            match source
                .strip_prefix('(')
                .and_then(|path| path.strip_suffix(')'))
            {
                Some(path) if Path::new(path).starts_with(root) => continue,
                _ => return Err(NoticeError::OtherSource(package.to_string())),
            }
        }
        if name.is_empty() || version.is_empty() {
            return Err(NoticeError::CargoLine(line.to_string()));
        }
        let krate = Crate {
            name: name.to_string(),
            version: version.to_string(),
            field: field.trim().to_string(),
        };
        if krate.field.is_empty() {
            return Err(NoticeError::NoLicenceField(krate));
        }
        crates.insert((krate.name.clone(), krate.version.clone()), krate);
    }
    Ok(crates.into_values().collect())
}

/// Where cargo keeps the sources that it fetched: `CARGO_HOME`, or
/// `.cargo` in the home folder, as cargo itself does.
fn cargo_home() -> Option<PathBuf> {
    match env::var_os("CARGO_HOME") {
        Some(home) if !home.is_empty() => Some(PathBuf::from(home)),
        _ => env::home_dir().map(|home| home.join(".cargo")),
    }
}

/// The folder of the source of a crate of crates.io:
/// `<cargo home>/registry/src/<index>/<name>-<version>`. The checksum in
/// `Cargo.lock` fixes its files, so any index folder that has it serves.
fn source_folder(home: &Path, krate: &Crate) -> Result<PathBuf, NoticeError> {
    let searched = home.join("registry").join("src");
    let not_found = || NoticeError::NoSource {
        krate: krate.clone(),
        searched: searched.clone(),
    };
    let mut indexes: Vec<PathBuf> = fs::read_dir(&searched)
        .map_err(|_| not_found())?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    indexes.sort();
    indexes
        .into_iter()
        .map(|index| index.join(format!("{}-{}", krate.name, krate.version)))
        .find(|folder| folder.join("Cargo.toml").is_file())
        .ok_or_else(not_found)
}

struct Entry {
    krate: Crate,
    /// Indexes in [`LICENCES`].
    chosen: Vec<usize>,
    text: String,
}

const RULE: &str =
    "================================================================================";

/// The notices as one text: a line for each crate, then each different
/// text once, with the crates that ship it. Everything is in a fixed
/// order, so the same crates give the same bytes.
fn render(mut entries: Vec<Entry>) -> String {
    entries.sort_by(|a, b| a.krate.cmp(&b.krate));
    let ids = |chosen: &[usize]| {
        chosen
            .iter()
            .map(|&index| LICENCES[index].id)
            .collect::<Vec<_>>()
            .join(" AND ")
    };

    let mut out = format!(
        "Rust crates\n\n\
         The programs hold the code of the {} crates below: each crate that\n\
         Vapor depends on, directly or through another crate. The Rust\n\
         standard library is not one of them. Each line names a crate, its\n\
         version, the licences that it offers, and in brackets the licence\n\
         that Vapor takes it under. The texts of the licences follow the\n\
         list, each with the crates that ship it.\n\n",
        entries.len()
    );
    for entry in &entries {
        out.push_str(&format!(
            "{}: {} [{}]\n",
            entry.krate,
            entry.krate.field,
            ids(&entry.chosen)
        ));
    }

    let mut groups: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for entry in &entries {
        groups.entry(&entry.text).or_default().push(entry);
    }
    let mut groups: Vec<(Vec<usize>, Vec<&Entry>)> = groups
        .into_values()
        .map(|members| {
            let mut chosen: Vec<usize> = members
                .iter()
                .flat_map(|entry| entry.chosen.iter().copied())
                .collect();
            chosen.sort_unstable();
            chosen.dedup();
            (chosen, members)
        })
        .collect();
    groups.sort_by(|a, b| (&a.0, &a.1[0].krate).cmp(&(&b.0, &b.1[0].krate)));

    for (chosen, members) in groups {
        let names = members
            .iter()
            .map(|entry| entry.krate.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "\n{RULE}\n{}: {names}\n\n{}\n",
            ids(&chosen),
            members[0].text
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(id: &str) -> usize {
        LICENCES
            .iter()
            .position(|licence| licence.id == id)
            .unwrap()
    }

    fn entry(name: &str, version: &str, field: &str, chosen: &[&str], text: &str) -> Entry {
        Entry {
            krate: Crate {
                name: name.into(),
                version: version.into(),
                field: field.into(),
            },
            chosen: chosen.iter().map(|id| index(id)).collect(),
            text: text.into(),
        }
    }

    #[test]
    fn the_tree_gives_each_crate_of_crates_io_once() {
        let output = "vapor-cli v0.2.0 (/work/core/cli)|GPL-3.0-only|\n\
                      vapor-shared v0.2.0 (/work/core/shared)|GPL-3.0-only| (*)\n\
                      clap v4.5.50|MIT OR Apache-2.0|\n\
                      \n\
                      clap_derive v4.5.49 (proc-macro)|MIT OR Apache-2.0|\n\
                      clap v4.5.50|MIT OR Apache-2.0| (*)\n\
                      webpki-roots v1.0.12|CDLA-Permissive-2.0|\n\
                      webpki-roots v0.26.11|CDLA-Permissive-2.0| (*)\n";
        let crates = parse_tree(output, Path::new("/work")).unwrap();
        let names: Vec<String> = crates.iter().map(ToString::to_string).collect();
        assert_eq!(
            names,
            [
                "clap 4.5.50",
                "clap_derive 4.5.49",
                "webpki-roots 0.26.11",
                "webpki-roots 1.0.12"
            ]
        );
        assert_eq!(crates[1].field, "MIT OR Apache-2.0");
    }

    #[test]
    fn a_crate_from_elsewhere_or_with_no_licence_field_stops_the_notices() {
        let root = Path::new("/work");
        for elsewhere in [
            "vendored v1.0.0 (/somewhere/vendored)",
            "neighbour v1.0.0 (/workshop/neighbour)",
            "forked v1.0.0 (https://github.com/someone/forked#0a1b2c3d)",
        ] {
            assert!(matches!(
                parse_tree(&format!("{elsewhere}|MIT|\n"), root),
                Err(NoticeError::OtherSource(package)) if package == elsewhere
            ));
        }
        assert!(matches!(
            parse_tree("bare v1.0.0||\n", root),
            Err(NoticeError::NoLicenceField(krate)) if krate.name == "bare"
        ));
        assert!(matches!(
            parse_tree("no fields\n", root),
            Err(NoticeError::CargoLine(_))
        ));
    }

    #[test]
    fn the_source_of_a_crate_is_in_the_first_index_folder_that_has_it() {
        let home = tempfile::tempdir().unwrap();
        let src = home.path().join("registry").join("src");
        for index in ["index.crates.io-b", "index.crates.io-a"] {
            fs::create_dir_all(src.join(index).join("memchr-2.7.6")).unwrap();
        }
        fs::write(
            src.join("index.crates.io-b/memchr-2.7.6/Cargo.toml"),
            "[package]",
        )
        .unwrap();
        let memchr = Crate {
            name: "memchr".into(),
            version: "2.7.6".into(),
            field: "MIT".into(),
        };
        assert_eq!(
            source_folder(home.path(), &memchr).unwrap(),
            src.join("index.crates.io-b/memchr-2.7.6")
        );

        let other = Crate {
            version: "2.7.5".into(),
            ..memchr
        };
        assert!(matches!(
            source_folder(home.path(), &other),
            Err(NoticeError::NoSource { searched, .. }) if searched == src
        ));
    }

    #[test]
    fn each_text_goes_in_once_with_the_crates_that_ship_it() {
        let text = render(vec![
            entry(
                "zerovec",
                "0.11.6",
                "Unicode-3.0",
                &["Unicode-3.0"],
                "UNICODE V3",
            ),
            entry("memchr", "2.7.6", "Unlicense OR MIT", &["MIT"], "MIT by A"),
            entry(
                "aho-corasick",
                "1.1.4",
                "Unlicense OR MIT",
                &["MIT"],
                "MIT by A",
            ),
            entry("clap", "4.5.50", "MIT OR Apache-2.0", &["MIT"], "MIT by B"),
            entry(
                "yoke",
                "0.8.3",
                "Unicode-3.0",
                &["Unicode-3.0"],
                "UNICODE V3",
            ),
        ]);
        let expected = format!(
            "Rust crates\n\n\
             The programs hold the code of the 5 crates below: each crate that\n\
             Vapor depends on, directly or through another crate. The Rust\n\
             standard library is not one of them. Each line names a crate, its\n\
             version, the licences that it offers, and in brackets the licence\n\
             that Vapor takes it under. The texts of the licences follow the\n\
             list, each with the crates that ship it.\n\n\
             aho-corasick 1.1.4: Unlicense OR MIT [MIT]\n\
             clap 4.5.50: MIT OR Apache-2.0 [MIT]\n\
             memchr 2.7.6: Unlicense OR MIT [MIT]\n\
             yoke 0.8.3: Unicode-3.0 [Unicode-3.0]\n\
             zerovec 0.11.6: Unicode-3.0 [Unicode-3.0]\n\
             \n{RULE}\nMIT: aho-corasick 1.1.4, memchr 2.7.6\n\nMIT by A\n\
             \n{RULE}\nMIT: clap 4.5.50\n\nMIT by B\n\
             \n{RULE}\nUnicode-3.0: yoke 0.8.3, zerovec 0.11.6\n\nUNICODE V3\n"
        );
        assert_eq!(text, expected);
    }

    #[test]
    fn the_same_crates_in_another_order_give_the_same_bytes() {
        let entries = || {
            vec![
                entry(
                    "ring",
                    "0.17.14",
                    "Apache-2.0 AND ISC",
                    &["Apache-2.0", "ISC"],
                    "RING",
                ),
                entry("itoa", "1.0.15", "MIT OR Apache-2.0", &["MIT"], "MIT"),
                entry("subtle", "2.6.1", "BSD-3-Clause", &["BSD-3-Clause"], "BSD"),
                entry(
                    "ryu",
                    "1.0.20",
                    "Apache-2.0 OR BSL-1.0",
                    &["Apache-2.0"],
                    "APACHE",
                ),
                entry("once_cell", "1.21.3", "MIT OR Apache-2.0", &["MIT"], "MIT"),
            ]
        };
        let mut reversed = entries();
        reversed.reverse();
        let mut rotated = entries();
        rotated.rotate_left(2);
        let first = render(entries());
        assert_eq!(render(reversed), first);
        assert_eq!(render(rotated), first);
        assert!(!first.contains('\r'));
        assert!(first.ends_with("BSD\n"));
    }

    /// `deny.toml` and the tool accept the same licences: a new one goes
    /// into both on purpose.
    #[test]
    fn the_tool_accepts_the_licences_that_deny_toml_accepts() {
        let deny =
            fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deny.toml"))
                .unwrap();
        let licenses = deny
            .split("[licenses]")
            .nth(1)
            .and_then(|section| section.split("allow = [").nth(1))
            .and_then(|list| list.split(']').next())
            .expect("deny.toml has an allow list under [licenses]");
        let mut allowed: Vec<&str> = licenses.split('"').skip(1).step_by(2).collect();
        let mut accepted: Vec<&str> = LICENCES.iter().map(|licence| licence.id).collect();
        allowed.sort_unstable();
        accepted.sort_unstable();
        assert_eq!(accepted, allowed);
    }
}
