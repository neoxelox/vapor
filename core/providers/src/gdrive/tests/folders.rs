//! The folders of a whole account, as a person chooses one.

use super::*;
use crate::folders::{FolderBrowser, FolderError, FolderState};

/// An account that answers the two queries of the browser: the folders
/// in a folder, and the objects of one name.
struct Account {
    /// The id of the folder around, the id, the name, and whether it is
    /// a folder.
    objects: Vec<(&'static str, &'static str, &'static str, bool)>,
}

impl HttpTransport for Account {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        assert_eq!(request.method, "GET", "a look writes nothing");
        let matches = |(around, _, name, is_folder): &&(&str, &str, &str, bool)| {
            let folders =
                format!("'{around}' in parents and trashed = false and mimeType = '{FOLDER_MIME}'");
            let named = format!(
                "'{around}' in parents and name = '{}' and trashed = false",
                escape_query(name)
            );
            let asks = |query: &str| {
                request
                    .url
                    .contains(&format!("?q={}&", oauth::url_encode(query)))
            };
            (*is_folder && asks(&folders)) || asks(&named)
        };
        let files: Vec<serde_json::Value> = self
            .objects
            .iter()
            .filter(matches)
            .map(|(_, id, name, is_folder)| {
                let mime = if *is_folder {
                    FOLDER_MIME
                } else {
                    "text/plain"
                };
                serde_json::json!({ "id": id, "name": name, "mimeType": mime })
            })
            .collect();
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({ "files": files }).to_string().into(),
        })
    }
}

fn at(names: &[&str]) -> String {
    format!("/{}", names.join("/"))
}

#[test]
fn an_account_keeps_the_contract_of_a_folder_browser() {
    let provider = provider_with(Arc::new(Account {
        objects: vec![
            (MY_DRIVE, "photos", "Photos", true),
            (MY_DRIVE, "empty", "empty", true),
            (MY_DRIVE, "cafe", "Caf\u{e9}", true),
            (MY_DRIVE, "notes", "notes.txt", false),
            ("photos", "album", "album", true),
            ("photos", "2024", "2024", true),
            ("photos", "a", "a.jpg", false),
            ("cafe", "menu", "menu", true),
        ],
    }));
    crate::folders::tests::contract(&provider, &at);
}

#[test]
fn names_that_only_drive_allows_are_in_the_list_and_take_no_wrong_folder() {
    let provider = provider_with(Arc::new(Account {
        objects: vec![
            (MY_DRIVE, "twin-1", "Trips", true),
            (MY_DRIVE, "twin-2", "Trips", true),
            (MY_DRIVE, "slash", "in/out", true),
            (MY_DRIVE, "space", "Notes ", true),
            (MY_DRIVE, "quote", "Ann's", true),
            (MY_DRIVE, "composed", "Caf\u{e9}", true),
            (MY_DRIVE, "decomposed", "Cafe\u{301}", true),
        ],
    }));
    let top = provider.folders_in("/").expect("the top");
    assert_eq!(top.parent, None);
    let rows: Vec<(&str, Option<&str>, usize)> = top
        .folders
        .iter()
        .map(|folder| (&*folder.name, folder.path.as_deref(), folder.same_name))
        .collect();
    assert_eq!(
        rows,
        [
            ("Ann's", Some("/Ann's"), 1),
            ("Cafe\u{301}", Some("/Cafe\u{301}"), 1),
            ("Caf\u{e9}", Some("/Caf\u{e9}"), 1),
            ("in/out", None, 1),
            ("Notes ", None, 1),
            ("Trips", Some("/Trips"), 2),
        ]
    );
    assert_eq!(provider.look_at("/Ann's"), Ok(FolderState::Exists));
    // The list gives each one. A typed name could mean either.
    for name in ["/Caf\u{e9}", "/Cafe\u{301}/new"] {
        let two = provider.as_stored(name).expect_err("two folders");
        assert!(matches!(two, FolderError::TwoNames(_)), "{two:?}");
    }
}

#[test]
fn a_list_reads_each_page_and_stops_at_its_limit() {
    let page = |from: usize, next: bool| {
        let files: Vec<serde_json::Value> = (from..from + 1_000)
            .map(|n| serde_json::json!({ "name": format!("{n:05}") }))
            .collect();
        let mut page = serde_json::json!({ "files": files });
        if next {
            page["nextPageToken"] = serde_json::json!("to ken");
        }
        page.to_string()
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    transport.push_response(200, page(0, true));
    transport.push_response(200, page(1_000, false));
    let provider = provider_with(transport.clone());
    let level = provider.folders_in("/").expect("two pages");
    assert_eq!((level.folders.len(), level.truncated), (2_000, false));
    let second = &transport.recorded_requests()[1].url;
    assert!(second.ends_with("&pageToken=to%20ken"), "{second}");

    let transport = Arc::new(ScriptedHttpTransport::new());
    for from in 0..5 {
        transport.push_response(200, page(from * 1_000, true));
    }
    let provider = provider_with(transport.clone());
    let level = provider.folders_in("/").expect("five pages");
    assert_eq!((level.folders.len(), level.truncated), (5_000, true));
    assert_eq!(transport.recorded_requests().len(), 5, "no page after it");
}

/// A typed name finds its stored form past the end of a list, and
/// asks for nothing after the last name with an accent.
#[test]
fn a_typed_name_is_compared_with_every_folder_of_its_level() {
    let page = |from: usize, last: Option<&str>| {
        let mut files: Vec<serde_json::Value> = (from..from + 1_000)
            .map(|n| serde_json::json!({ "name": format!("{n:05}") }))
            .collect();
        let mut page = serde_json::json!({});
        match last {
            Some(name) => files.push(serde_json::json!({ "name": name })),
            None => page["nextPageToken"] = serde_json::json!(format!("after {from}")),
        }
        page["files"] = serde_json::json!(files);
        page.to_string()
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    for from in 0..5 {
        transport.push_response(200, page(from * 1_000, None));
    }
    transport.push_response(200, page(5_000, Some("Caf\u{e9}")));
    let provider = provider_with(transport.clone());
    assert_eq!(
        provider.as_stored("/Cafe\u{301}/a/b").as_deref(),
        Ok("/Caf\u{e9}/a/b")
    );
    assert_eq!(
        transport.recorded_requests().len(),
        6,
        "six pages of the top, and no look for the names after the accent"
    );
}

#[test]
fn the_account_has_the_address_that_google_gives() {
    for (answer, email) in [
        (
            r#"{"user":{"emailAddress":"a@example.test"}}"#,
            Some("a@example.test"),
        ),
        (r#"{"user":{}}"#, None),
        ("{}", None),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        transport.push_response(200, answer);
        let provider = provider_with(transport.clone());
        assert_eq!(provider.account_email().expect("about").as_deref(), email);
        let asked = &transport.recorded_requests()[0].url;
        assert!(
            asked.ends_with("/about?fields=user(emailAddress,photoLink)"),
            "{asked}"
        );
    }
}

/// The link opens the picture for everybody, and the sign-in opens every file.
#[test]
fn the_picture_of_the_account_comes_from_google_and_with_no_sign_in() {
    let link = "https://lh3.googleusercontent.com/a/picture=s64";
    let transport = Arc::new(ScriptedHttpTransport::new());
    transport.push_response(200, format!(r#"{{"user":{{"photoLink":"{link}"}}}}"#));
    transport.push_response(200, "a picture");
    transport.push_response(200, "x".repeat(256 * 1024 + 1));
    transport.push_response(404, "none");
    let provider = provider_with(transport.clone());
    let account = provider.account().expect("about");
    assert_eq!(
        (account.email, account.picture_link.as_deref()),
        (None, Some(link))
    );
    assert_eq!(
        provider.account_picture(link).as_deref(),
        Some(&b"a picture"[..])
    );
    assert_eq!(provider.account_picture(link), None, "too large");
    assert_eq!(provider.account_picture(link), None, "no such picture");
    for request in &transport.recorded_requests()[1..] {
        assert!(
            request.headers.iter().all(|(name, _)| name == "Accept"),
            "{:?}",
            request.headers
        );
    }

    let asked = transport.recorded_requests().len();
    for elsewhere in [
        "http://lh3.googleusercontent.com/a",
        "https://googleusercontent.com.example.test/a",
        "https://example.test/lh3.googleusercontent.com",
        "https://example.test#.googleusercontent.com",
        "https://a@example.test:1.googleusercontent.com/a",
        "file:///etc/hosts",
        "",
    ] {
        assert_eq!(provider.account_picture(elsewhere), None, "{elsewhere}");
    }
    assert_eq!(
        transport.recorded_requests().len(),
        asked,
        "nobody else is asked"
    );
}
