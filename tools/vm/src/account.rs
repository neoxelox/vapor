//! The Google Drive test account of a run with `--drive`: the folder of
//! the run in it, and the way of its sign-in into a guest.
//!
//! The sign-in goes into a guest on the standard input of a command. No
//! argument on this Mac, no file, and no shared directory has it, and the
//! run deletes the guest at its end. The OAuth client takes the same way,
//! because an installer can have none. What a scenario leaves on this Mac
//! is searched for the sign-in and for the secret of the client before the
//! harness prints a word of its result. The address of the account is
//! private too, and the same search looks for it. A picture and a video
//! cannot be searched: one of Settings or of the setup can show the
//! address.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use vapor_e2e::Failure;
use vapor_e2e::cloud::CloudSide;
use vapor_e2e::drive::{ADDRESS, DriveRun, SignIn};
use vapor_e2e::report::Verdict;
use vapor_e2e::runner::{remove_leaks, stop_on_a_signal};
use vapor_e2e::secrets::SecretGuard;
use vapor_shared::constants::env;

use crate::guest::Guest;
use crate::runner::ScenarioResult;
use crate::scenario::CONTROLS;

pub struct TestAccount {
    run: Arc<DriveRun>,
    address: String,
}

impl TestAccount {
    /// Asks Google for the account and makes the folder of the run. A
    /// sign-in that is missing or over is the failure. From here on a
    /// signal ends the run the usual way, so the folder and the guest go.
    pub fn open(repo_root: &Path, run_id: &str) -> Result<Self, Failure> {
        stop_on_a_signal();
        let run = DriveRun::start_for_a_guest(repo_root, run_id)?;
        let address = run.account_address()?;
        Ok(Self { run, address })
    }

    /// The address of the account, to compare with the screen. It goes
    /// into no text that a scenario writes.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Makes an empty folder at `path`, from the top of the account. Only
    /// for a path in the folder of the run.
    pub fn make_folder(&self, path: &str) -> Result<(), Failure> {
        self.run.make_folder(path)
    }

    /// Makes a new file in the folder `path`, also when one has the name.
    pub fn make_file(&self, path: &str, name: &str, bytes: &[u8]) -> Result<String, Failure> {
        let folder = self.folder_id(path)?;
        self.run.make_file(&folder, name, bytes)
    }

    /// The id of the folder at `path`, from the top of the account. It goes
    /// into no text that a scenario writes.
    pub fn folder_id(&self, path: &str) -> Result<String, Failure> {
        self.run
            .folder_id(path)?
            .ok_or_else(|| Failure::new(format!("the account has no folder {path}")))
    }

    /// The name of the folder of the run, at the top of the account.
    pub fn folder(&self) -> &str {
        self.run.folder()
    }

    /// The cloud folder of a scenario, as the `cloudRoot` of a profile.
    pub fn cloud_root(&self, scenario: &str) -> String {
        self.run.scenario_root(scenario)
    }

    /// The other device for the cloud folder `cloud_root`, which it
    /// makes. `scratch` is a directory for the bytes on their way.
    pub fn other_device(&self, cloud_root: &str, scratch: &Path) -> Result<CloudSide, Failure> {
        self.run.cloud_side(cloud_root, scratch)
    }

    /// Runs `script` in the guest with the sign-in of the account on its
    /// standard input, as `vapor auth login --token -` reads it.
    pub fn sign_in(&self, guest: &Guest, script: &str) -> Result<String, Failure> {
        guest.sh_with_input(script, &self.run.sign_in()?.document())
    }

    /// The same with an access token that is over. A daemon that syncs
    /// after it got a new one from Google, with the refresh token of the
    /// account and with the client.
    pub fn sign_in_that_needs_a_refresh(
        &self,
        guest: &Guest,
        script: &str,
    ) -> Result<String, Failure> {
        guest.sh_with_input(script, &self.run.sign_in()?.with_an_expired_access_token())
    }

    /// The same with a sign-in that Google refuses.
    pub fn sign_in_that_google_refuses(
        &self,
        guest: &Guest,
        script: &str,
    ) -> Result<String, Failure> {
        guest.sh_with_input(script, &SignIn::that_the_cloud_refuses())
    }

    /// Gives each program that launchd starts in the guest from now on
    /// the OAuth client of this checkout: the installer of a build in CI
    /// has none. In the guest, and for the moment of that command, the
    /// client is an argument of `launchctl`. The programs also get the log
    /// level `debug` ([`take_client`]).
    pub(crate) fn give_client(&self, guest: &Guest) -> Result<(), Failure> {
        let client = self.run.client();
        let secret = client.client_secret.as_deref().unwrap_or_default();
        guest
            .sh_with_input(&take_client(), &format!("{}\n{secret}\n", client.client_id))
            .map(drop)
    }

    /// `text` with nothing of the account in it.
    pub(crate) fn scrub(&self, text: &str) -> String {
        self.run.guard.scrub(text).0
    }

    /// Takes everything of the account out of what a scenario leaves.
    pub(crate) fn clean(&self, result: &mut ScenarioResult) {
        clean(result, &self.run.guard);
    }

    /// Ends the run in the account ([`DriveRun::finish`]), and searches
    /// what the run left in `dir`. Gives what is wrong.
    pub(crate) fn close(&self, dir: &Path, green: bool) -> Vec<String> {
        let mut faults = Vec::new();
        if let Err(failure) = self.run.finish(green) {
            faults.push(self.scrub(&failure.message));
        }
        // The provider in the harness logs into the second one.
        for place in [dir, &vapor_shared::runtime_paths::vapor_directory()] {
            faults.extend(remove_leaks(place, place, &self.run.guard));
        }
        faults
    }
}

/// The script that reads the client, one value on a line. The daemon logs each
/// request here: without them nobody can say afterwards which one took long.
fn take_client() -> String {
    format!(
        "IFS= read -r id && IFS= read -r secret && launchctl setenv {} \"$id\" \
         && launchctl setenv {} \"$secret\" && launchctl setenv {} debug",
        env::VAPOR_GDRIVE_CLIENT_ID,
        env::VAPOR_GDRIVE_CLIENT_SECRET,
        env::VAPOR_LOG_LEVEL
    )
}

/// Takes each secret out of what a scenario leaves, before the harness
/// prints its result: the texts lose it, and a file that holds one is
/// removed. A finding fails the scenario and names the kind of secret.
///
/// The address of the account is on the screen where Settings names the
/// account. So the texts of a failure and the list of the controls can
/// have it with no fault of the product, and they lose it in silence. In
/// a log it is a fault like any other.
fn clean(result: &mut ScenarioResult, guard: &SecretGuard) {
    let mut found = BTreeSet::new();
    let mut scrub = |text: &str| {
        let (clean, kinds) = guard.scrub(text);
        found.extend(kinds.into_iter().filter(|kind| kind != ADDRESS));
        clean
    };
    for text in result.reasons.iter_mut().chain(&mut result.notes) {
        *text = scrub(text);
    }
    let dir = Path::new(&result.evidence);
    let controls = dir.join(CONTROLS);
    if let Ok(text) = fs::read_to_string(&controls) {
        // A write that fails leaves the file to the search below.
        let _ = fs::write(&controls, scrub(&text));
    }
    let mut faults: Vec<String> = found
        .into_iter()
        .map(|what| format!("what the scenario was about to print held {what}"))
        .collect();
    faults.extend(remove_leaks(dir, dir, guard));
    if !faults.is_empty() {
        result.verdict = Verdict::Fail;
        result.reasons.append(&mut faults);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "fixture-refresh-token-9876543210";
    const ACCOUNT: &str = "test-account@example.test";

    fn guard() -> SecretGuard {
        let guard = SecretGuard::new();
        guard.watch("the refresh token of the test account", SECRET);
        guard.watch(ADDRESS, ACCOUNT);
        guard
    }

    fn result(dir: &Path, verdict: Verdict, reasons: &[&str]) -> ScenarioResult {
        ScenarioResult {
            id: "V00".to_string(),
            name: "nothing".to_string(),
            proves: "nothing".to_string(),
            verdict,
            reasons: reasons.iter().map(ToString::to_string).collect(),
            seconds: 0.0,
            load_at_start: None,
            load_at_end: None,
            guest: None,
            started_at: None,
            evidence: dir.display().to_string(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn a_failure_on_the_page_of_the_account_loses_the_address_and_nothing_else() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let controls = dir.path().join(CONTROLS);
        fs::write(
            &controls,
            format!(r#"[{{"value":"Signed in as {ACCOUNT}"}}]"#),
        )
        .expect("writes");
        let reason = format!("the row says \"Signed in as {ACCOUNT}\"");
        let mut result = result(dir.path(), Verdict::Fail, &[&reason]);
        clean(&mut result, &guard());
        assert_eq!(
            result.reasons,
            [format!(
                "the row says \"Signed in as [removed: {ADDRESS}]\""
            )]
        );
        let left = fs::read_to_string(&controls).expect("the controls stay");
        assert!(left.contains("Signed in as [removed"), "{left}");
        assert!(!left.contains(ACCOUNT), "{left}");
    }

    #[test]
    fn a_log_with_the_address_or_the_sign_in_fails_a_green_scenario_and_goes() {
        for private in [ACCOUNT, SECRET] {
            let dir = tempfile::tempdir().expect("a temporary directory");
            fs::create_dir(dir.path().join("logs")).expect("makes");
            let log = dir.path().join("logs").join("vapord.log");
            fs::write(&log, format!("1 [INFO] signed in: {private}\n")).expect("writes");
            let mut result = result(dir.path(), Verdict::Pass, &[]);
            clean(&mut result, &guard());
            assert_eq!(result.verdict, Verdict::Fail);
            assert!(!log.exists(), "the log stays");
            let [reason] = &result.reasons[..] else {
                panic!("one reason, not {:?}", result.reasons);
            };
            assert!(reason.contains("vapord.log"), "{reason}");
            assert!(!reason.contains(private), "{reason}");
        }
    }

    #[test]
    fn a_reason_with_the_sign_in_loses_it_and_says_so() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let mut result = result(dir.path(), Verdict::Fail, &[SECRET]);
        clean(&mut result, &guard());
        assert_eq!(result.reasons.len(), 2, "{:?}", result.reasons);
        assert!(!result.reasons.concat().contains(SECRET));
    }

    #[test]
    fn a_clean_green_scenario_stays_green() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        fs::write(dir.path().join("status.txt"), "Idle\n").expect("writes");
        let mut result = result(dir.path(), Verdict::Pass, &[]);
        clean(&mut result, &guard());
        assert_eq!(result.verdict, Verdict::Pass);
        assert!(result.reasons.is_empty());
        assert!(dir.path().join("status.txt").exists());
    }

    #[test]
    fn the_client_is_read_from_the_input_and_the_script_has_no_value() {
        let script = take_client();
        assert!(script.starts_with("IFS= read -r id"), "{script}");
        assert!(
            !script.contains("setenv VAPOR_GDRIVE_CLIENT_ID '"),
            "{script}"
        );
    }
}
