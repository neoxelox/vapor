//! The notices of the two programs of this workspace, for the host: each
//! crate that they link has a licence that Vapor accepts and a licence
//! text in its source. A new dependency with neither fails here, at its
//! pull request, and not at the package build of a release.

use std::path::Path;

use vapor_notices::{Request, write_notices};

#[test]
fn every_crate_that_vapor_and_vapord_link_has_its_notice() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let packages = ["vapor-cli".to_string(), "vapor-daemon".to_string()];
    let text = write_notices(&Request {
        manifest: &manifest,
        target: None,
        packages: &packages,
    })
    .unwrap_or_else(|error| panic!("{error}"));
    // The package checks of the Mac app and its guest scenario look for
    // the same three crates.
    for linked in ["clap ", "ring ", "rusqlite "] {
        assert!(
            text.lines().any(|line| line.starts_with(linked)),
            "the notices name no crate `{}`",
            linked.trim()
        );
    }
    assert!(
        !text.lines().any(|line| line.starts_with("vapor-")),
        "the notices name a crate of the workspace"
    );
}
