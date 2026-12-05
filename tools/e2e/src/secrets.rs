//! The check that a sign-in never lands where a person or a tool can
//! read it: a file that a run leaves under `.vapor/e2e/`, the report,
//! or a line on the console.
//!
//! A Google Drive run holds real credentials of the test account. The
//! harness keeps them in memory and hands them to the product on a
//! pipe. This module is the proof that nothing else happened: it
//! searches every file of a sandbox, and every text the harness is
//! about to print, for the secrets the run knows and for anything that
//! has the shape of a Google token. A finding names the file and the
//! kind of secret, never the secret.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A secret shorter than this is not searched for: it would match by
/// chance, and no credential is that short.
const SHORTEST_SECRET: usize = 12;

/// What a Google credential starts with, and how many characters of
/// its alphabet have to follow for a text to count as one. A token
/// that the daemon got from a refresh during the run is not known to
/// the harness, so it is found by this shape. The fixtures of the
/// repository (`ya29.test`) are shorter. A refresh token is also
/// searched for as the body of a token request spells it.
const SHAPES: [(&str, &str); 4] = [
    ("ya29.", "a Google access token"),
    ("1//", "a Google refresh token"),
    ("1%2F%2F", "a Google refresh token"),
    ("GOCSPX-", "a Google OAuth client secret"),
];
const SHAPE_TAIL: usize = 24;

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Leak {
    pub path: PathBuf,
    /// Which secret, in words: "the refresh token of the test account".
    pub what: String,
}

#[derive(Debug, Default)]
pub struct SecretGuard {
    /// What to search for, each with its name in a finding.
    known: Mutex<Vec<(String, Vec<u8>)>>,
}

impl SecretGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a secret to search for, as it is and as a URL or a form
    /// body spells it. `what` names it in a finding.
    pub fn watch(&self, what: &str, secret: &str) {
        if secret.len() < SHORTEST_SECRET {
            return;
        }
        let mut known = self
            .known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for form in [secret.to_string(), percent_encoded(secret)] {
            if !known.iter().any(|(_, bytes)| bytes == form.as_bytes()) {
                known.push((what.to_string(), form.into_bytes()));
            }
        }
    }

    fn known(&self) -> Vec<(String, Vec<u8>)> {
        self.known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The kinds of secret that `bytes` holds.
    fn kinds_in(&self, bytes: &[u8], known: &[(String, Vec<u8>)]) -> BTreeSet<String> {
        let mut kinds = BTreeSet::new();
        for (what, secret) in known {
            if contains(bytes, secret) {
                kinds.insert(what.clone());
            }
        }
        for (start, what) in SHAPES {
            if shape_spans(bytes, start.as_bytes()).next().is_some() {
                kinds.insert(format!("{what} (by its shape)"));
            }
        }
        kinds
    }

    /// `text` with every secret replaced by a note, and the kinds of
    /// secret that were in it. For everything the harness prints or
    /// writes into its report.
    pub fn scrub(&self, text: &str) -> (String, Vec<String>) {
        let known = self.known();
        let kinds = self.kinds_in(text.as_bytes(), &known);
        if kinds.is_empty() {
            return (text.to_string(), Vec::new());
        }
        let mut clean = text.to_string();
        for (what, secret) in &known {
            if let Ok(secret) = std::str::from_utf8(secret) {
                clean = clean.replace(secret, &format!("[removed: {what}]"));
            }
        }
        for (start, what) in SHAPES {
            loop {
                let Some((from, to)) = shape_spans(clean.as_bytes(), start.as_bytes()).next()
                else {
                    break;
                };
                clean.replace_range(from..to, &format!("[removed: {what}]"));
            }
        }
        (clean, kinds.into_iter().collect())
    }

    /// The kinds of secret that the file at `path` holds. A file is
    /// read in pieces that overlap, so a secret across two pieces is
    /// found and a large payload costs no memory.
    pub fn scan_file(&self, path: &Path) -> std::io::Result<Vec<String>> {
        let known = self.known();
        let overlap = known
            .iter()
            .map(|(_, secret)| secret.len())
            .chain(SHAPES.iter().map(|(start, _)| start.len() + SHAPE_TAIL))
            .max()
            .unwrap_or(0);
        let mut file = fs::File::open(path)?;
        let mut window: Vec<u8> = Vec::new();
        let mut piece = vec![0_u8; 1 << 20];
        let mut kinds = BTreeSet::new();
        loop {
            let read = file.read(&mut piece)?;
            if read == 0 {
                break;
            }
            window.extend_from_slice(&piece[..read]);
            kinds.extend(self.kinds_in(&window, &known));
            let keep = window.len().min(overlap);
            window.drain(..window.len() - keep);
        }
        Ok(kinds.into_iter().collect())
    }

    /// Every file under `root` that holds a secret. Links are not
    /// followed and special files are not opened. A file that cannot
    /// be read is a finding too: it was not proved clean.
    pub fn scan_tree(&self, root: &Path) -> Vec<Leak> {
        let mut leaks = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                match fs::read_dir(&path) {
                    Ok(entries) => pending.extend(entries.flatten().map(|entry| entry.path())),
                    Err(error) => leaks.push(Leak {
                        path,
                        what: format!("a folder that could not be read ({error})"),
                    }),
                }
            } else if metadata.is_file() {
                match self.scan_file(&path) {
                    Ok(kinds) => leaks.extend(kinds.into_iter().map(|what| Leak {
                        path: path.clone(),
                        what,
                    })),
                    Err(error) => leaks.push(Leak {
                        path,
                        what: format!("a file that could not be read ({error})"),
                    }),
                }
            }
        }
        leaks.sort_by(|a, b| (&a.path, &a.what).cmp(&(&b.path, &b.what)));
        leaks
    }
}

/// `text` with every byte but the unreserved ones of RFC 3986 as `%XX`.
fn percent_encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Every place in `bytes` where `start` is followed by at least
/// [`SHAPE_TAIL`] token characters, as `(from, to)` of the whole token.
fn shape_spans<'a>(bytes: &'a [u8], start: &'a [u8]) -> impl Iterator<Item = (usize, usize)> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        while from + start.len() <= bytes.len() {
            if &bytes[from..from + start.len()] == start {
                let tail = bytes[from + start.len()..]
                    .iter()
                    .take_while(|byte| is_token_byte(**byte))
                    .count();
                if tail >= SHAPE_TAIL {
                    let span = (from, from + start.len() + tail);
                    from = span.1;
                    return Some(span);
                }
            }
            from += 1;
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const ACCESS: &str = "fixture-access-token-0123456789";
    const REFRESH: &str = "fixture-refresh-token-9876543210";

    fn guard() -> SecretGuard {
        let guard = SecretGuard::new();
        guard.watch("the access token of the test account", ACCESS);
        guard.watch("the refresh token of the test account", REFRESH);
        guard
    }

    #[test]
    fn a_secret_in_any_file_of_a_sandbox_is_found_and_named_without_its_value() {
        let sandbox = TempDir::new().expect("temp");
        let root = sandbox.path();
        fs::create_dir_all(root.join("home/logs")).unwrap();
        fs::create_dir_all(root.join("home/state")).unwrap();
        fs::write(root.join("home/vapor.json"), br#"{"provider":"gdrive"}"#).unwrap();
        fs::write(
            root.join("home/logs/daemon.log"),
            format!("1 [INFO] (providers): refreshed. token={ACCESS}\n"),
        )
        .unwrap();
        // A binary file, as a state database is.
        let mut database = vec![0_u8, 159, 146, 150];
        database.extend_from_slice(REFRESH.as_bytes());
        database.extend_from_slice(&[0, 255]);
        fs::write(root.join("home/state/vapor.sqlite"), database).unwrap();
        fs::write(root.join("primary-daemon.out"), b"nothing here\n").unwrap();

        let leaks = guard().scan_tree(root);
        let found: Vec<(PathBuf, &str)> = leaks
            .iter()
            .map(|leak| {
                (
                    leak.path.strip_prefix(root).unwrap().to_path_buf(),
                    leak.what.as_str(),
                )
            })
            .collect();
        assert_eq!(
            found,
            vec![
                (
                    Path::new("home").join("logs").join("daemon.log"),
                    "the access token of the test account"
                ),
                (
                    Path::new("home").join("state").join("vapor.sqlite"),
                    "the refresh token of the test account"
                ),
            ]
        );
        for leak in &leaks {
            assert!(!leak.what.contains(ACCESS) && !leak.what.contains(REFRESH));
        }
    }

    #[test]
    fn a_secret_across_two_pieces_of_a_large_file_is_found() {
        let sandbox = TempDir::new().expect("temp");
        let path = sandbox.path().join("big.bin");
        // The secret starts 5 bytes before the end of the first piece.
        let mut bytes = vec![b'.'; (1 << 20) - 5];
        bytes.extend_from_slice(REFRESH.as_bytes());
        bytes.extend(std::iter::repeat_n(b'.', 3 << 20));
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            guard().scan_file(&path).expect("scan"),
            vec!["the refresh token of the test account".to_string()]
        );
    }

    #[test]
    fn a_token_that_the_harness_never_saw_is_found_by_its_shape() {
        let sandbox = TempDir::new().expect("temp");
        let refreshed = format!("ya29.{}", "a0AbCd-_".repeat(6));
        fs::write(sandbox.path().join("daemon.log"), &refreshed).unwrap();
        let leaks = guard().scan_tree(sandbox.path());
        assert_eq!(leaks.len(), 1);
        assert_eq!(leaks[0].what, "a Google access token (by its shape)");

        // A refresh token in the body of a token request.
        let encoded = format!(
            "grant_type=refresh_token&refresh_token=1%2F%2F{}",
            "0gAbCdEf".repeat(5)
        );
        assert_eq!(
            guard().scrub(&encoded).1,
            vec!["a Google refresh token (by its shape)".to_string()]
        );
        let known = SecretGuard::new();
        known.watch(
            "the refresh token of the test account",
            "fixture/refresh/token",
        );
        assert_eq!(
            known
                .scrub("body: refresh_token=fixture%2Frefresh%2Ftoken")
                .1,
            vec!["the refresh token of the test account".to_string()]
        );

        // The fixtures of the repository and a path with two slashes
        // are no tokens.
        let harmless = "ya29.test 1//rt 1//old https://example.test/a//b GOCSPX-fixture";
        assert_eq!(guard().scrub(harmless).1, Vec::<String>::new());
    }

    #[test]
    fn a_text_for_the_console_loses_its_secrets_and_says_which() {
        let refreshed = format!("1//{}", "0gAbCdEf".repeat(5));
        let text = format!("status: token {ACCESS} and {refreshed}, then more");
        let (clean, kinds) = guard().scrub(&text);
        assert_eq!(
            clean,
            "status: token [removed: the access token of the test account] and [removed: a \
             Google refresh token], then more"
        );
        assert_eq!(
            kinds,
            vec![
                "a Google refresh token (by its shape)".to_string(),
                "the access token of the test account".to_string(),
            ]
        );
        let (same, none) = guard().scrub("a line with no secret");
        assert_eq!(same, "a line with no secret");
        assert!(none.is_empty());
    }

    #[test]
    fn a_short_value_is_not_searched_for_and_a_link_is_not_followed() {
        let guard = SecretGuard::new();
        guard.watch("too short", "abc");
        assert_eq!(guard.scrub("abc abc").1, Vec::<String>::new());

        #[cfg(unix)]
        {
            let outside = TempDir::new().expect("temp");
            fs::write(outside.path().join("secret.txt"), ACCESS).unwrap();
            let sandbox = TempDir::new().expect("temp");
            std::os::unix::fs::symlink(outside.path(), sandbox.path().join("link")).unwrap();
            assert!(super::tests::guard().scan_tree(sandbox.path()).is_empty());
        }
    }
}
