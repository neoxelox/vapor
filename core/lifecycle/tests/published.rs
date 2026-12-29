//! `lifecycle.json` as each published version wrote it still reads, and a
//! write of this build loses none of its keys. A file that does not read
//! stops the supervisor, and with it every restart of the daemon.

use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;
use vapor_lifecycle::{JsonFileLifecycleStateStore, LifecycleStateStore};

#[test]
fn the_state_of_each_published_version_reads_and_keeps_its_keys() {
    let published = Path::new(env!("CARGO_MANIFEST_DIR")).join("../daemon/tests/published");
    let mut seen = 0;
    for version in std::fs::read_dir(published).expect("the versions") {
        let recorded = (version.expect("a version").path()).join("vapor-dir/state/lifecycle.json");
        if !recorded.is_file() {
            continue;
        }
        seen += 1;
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("lifecycle.json");
        std::fs::copy(&recorded, &path).expect("a copy");
        let read = |path: &Path| -> Value {
            serde_json::from_slice(&std::fs::read(path).expect("the file")).expect("JSON")
        };
        let written = read(&path);

        let store = JsonFileLifecycleStateStore::new(path.clone());
        let state = store.load().expect("it reads").expect("a state");
        assert_eq!(
            Value::from(state.daemon_should_be_running),
            written["daemonShouldBeRunning"]
        );
        store.save(&state).expect("a write");
        let again = read(&path);
        for (key, value) in written.as_object().expect("an object") {
            assert_eq!(again.get(key), Some(value), "{}: {key}", recorded.display());
        }
    }
    assert!(seen > 0, "no published version is recorded");
}
