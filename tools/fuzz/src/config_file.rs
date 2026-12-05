//! `vapor.json`, which the user edits by hand, through the loader that
//! the daemon, the CLI, and the lifecycle layer share.

use std::fs;

use serde_json::Value;
use vapor_shared::config::{VaporConfig, load_from, load_from_document};
use vapor_shared::constants::runtime::CONFIGURATION_FILE_NAME;
use vapor_shared::runtime_paths::write_config_document;

pub fn config_file(data: &[u8]) {
    let temp = tempfile::tempdir().expect("a temporary directory");
    let path = temp.path().join(CONFIGURATION_FILE_NAME);
    fs::write(&path, data).expect("write vapor.json");

    let loaded = load_from(&path);
    assert_eq!(
        fs::read(&path).expect("read vapor.json"),
        data,
        "the load changed the file"
    );
    // Only the daemon writes the device id; a hand-written one is read
    // the same way.
    let _ = vapor_shared::device_id::persisted(&path);

    // An editor's byte-order mark at the start is not a part of the text.
    let document = std::str::from_utf8(data)
        .ok()
        .map(|text| text.strip_prefix('\u{feff}').unwrap_or(text))
        .filter(|text| !text.trim().is_empty())
        .map(serde_json::from_str::<Value>);
    let object = match document {
        Some(Ok(Value::Object(object))) => object,
        Some(_) => {
            assert!(loaded.unreadable, "a file that is not a JSON object loaded");
            assert_eq!(loaded.config, VaporConfig::default(), "defaults");
            assert!(
                loaded.load_issue.is_some(),
                "no issue for an unreadable file"
            );
            return;
        }
        None => {
            // Not UTF-8 is unreadable; blank is defaults with an issue.
            assert_eq!(loaded.config, VaporConfig::default(), "defaults");
            assert!(loaded.load_issue.is_some(), "no issue for an empty file");
            return;
        }
    };

    assert!(!loaded.unreadable, "a JSON object is unreadable");
    let issue = loaded.load_issue.as_deref().unwrap_or_default();
    for key in &loaded.invalid_keys {
        assert!(
            issue.contains(key),
            "the issue does not name the invalid `{key}`"
        );
    }
    assert_eq!(
        load_from_document(&object),
        loaded,
        "a surface that checks an edit reads the file another way than the daemon"
    );

    // Every surface writes the whole document back after an edit. The
    // keys it did not touch must keep their meaning.
    write_config_document(&path, &Value::Object(object)).expect("write the document back");
    assert_eq!(
        load_from(&path),
        loaded,
        "the document written back loads to another configuration"
    );
}
