//! The one module that starts `tart`. Everything the tier does to a
//! virtual machine goes through here, so the rules live in one place:
//! the harness only ever changes a VM whose name starts with
//! [`VM_PREFIX`], and it never pulls an image during a run.

use std::path::Path;
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vapor_e2e::Failure;

use crate::host::{Clock, Host, Printed, Running, ThisMac};

/// The image every guest is cloned from. Pinned by digest, so a run
/// tests the same guest on every machine. A new digest is a change set
/// of its own that runs the tier.
pub const IMAGE_REPOSITORY: &str = "ghcr.io/cirruslabs/macos-golden-gate-base";
pub const IMAGE_DIGEST: &str =
    "sha256:4859ea9483a1f6e377301f23a5243798044266a373fc36635e9dcd045e09292f";

/// Every VM the harness makes has this prefix, and the harness deletes
/// nothing without it.
pub const VM_PREFIX: &str = "vapor-vm-";

/// macOS guests need this Tart for the macOS 27 images.
pub const MIN_TART_VERSION: (u32, u32, u32) = (2, 33, 0);

/// Apple permits two macOS guests on one host at a time.
pub const MAX_MACOS_GUESTS: usize = 2;

/// The screen of a guest, so screenshots have one size on every host.
pub const DISPLAY: &str = "1440x900";

/// The size of a guest's disk, in GB. The disk of the image is 50 GB
/// and has 7.5 GB free, which macOS takes for a low disk (see
/// [`Guest::grow_disk`](crate::guest::Guest::grow_disk)). The file on
/// the host grows only with what a guest writes.
const DISK_SIZE: &str = "60";

/// How long a call of Tart gets. Most of them run under the lock that
/// every checkout on the Mac shares, so one that hangs must end. Each
/// of these answers in about a second on an idle Mac.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);
/// The same for a list. Tart reads the disk image of each VM that does
/// not run, one after the other, so a list takes most of a second for
/// each on an idle Mac. A store keeps the prepared guests of earlier
/// recipes, so it can hold many.
const LIST_LIMIT: Duration = Duration::from_secs(60);
/// The same for a call that copies, moves, or removes the files of a
/// VM, or tells it to save itself.
const CHANGE_LIMIT: Duration = Duration::from_secs(60);
/// How long Tart waits for a VM to stop before it ends the VM, in
/// seconds, and how long the whole call gets.
const STOP_GRACE: &str = "30";
const STOP_LIMIT: Duration = Duration::from_secs(45);
/// The image is 32 GB: this is a link of 12 Mbit each second.
const PULL_LIMIT: Duration = Duration::from_secs(6 * 60 * 60);

/// How often a wait asks for what it waits for.
const POLL: Duration = Duration::from_millis(250);

pub fn image() -> String {
    format!("{IMAGE_REPOSITORY}@{IMAGE_DIGEST}")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Vm {
    pub name: String,
    /// `local` for a clone, `OCI` for a pulled image.
    pub source: String,
    /// `running`, `stopped`, or `suspended`.
    pub state: String,
}

impl Vm {
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }

    /// Whether the VM was saved to disk: a clone of it resumes.
    pub fn is_suspended(&self) -> bool {
        self.state == "suspended"
    }

    pub fn is_ours(&self) -> bool {
        self.source == "local" && self.name.starts_with(VM_PREFIX)
    }
}

/// What the harness asks of Tart's store when it gives out the places
/// for guests and when it cleans. The harness uses [`Tart`]; a test
/// uses a store in memory, so no test needs a real guest.
pub trait Store {
    fn list(&self) -> Result<Vec<Vm>, Failure>;
    /// Whether a VM runs macOS. Apple's limit of two guests counts
    /// macOS guests only, and `tart list` does not say what a VM runs.
    /// With no answer it counts as one.
    fn is_macos(&self, name: &str) -> bool;
    fn clone_vm(&self, source: &str, name: &str) -> Result<(), Failure>;
    /// Stops a VM. A VM that does not run is not an error.
    fn stop(&self, name: &str) -> Result<(), Failure>;
    fn delete(&self, name: &str) -> Result<(), Failure>;
}

impl<T: Store + ?Sized> Store for &T {
    fn list(&self) -> Result<Vec<Vm>, Failure> {
        (**self).list()
    }

    fn is_macos(&self, name: &str) -> bool {
        (**self).is_macos(name)
    }

    fn clone_vm(&self, source: &str, name: &str) -> Result<(), Failure> {
        (**self).clone_vm(source, name)
    }

    fn stop(&self, name: &str) -> Result<(), Failure> {
        (**self).stop(name)
    }

    fn delete(&self, name: &str) -> Result<(), Failure> {
        (**self).delete(name)
    }
}

/// A host directory a guest sees under `/Volumes/My Shared Files/<name>`.
#[derive(Clone, Debug)]
pub struct Share<'a> {
    pub name: &'a str,
    pub path: &'a Path,
    pub read_only: bool,
}

fn ours(name: &str) -> Result<(), Failure> {
    if name.starts_with(VM_PREFIX) && name.len() > VM_PREFIX.len() {
        Ok(())
    } else {
        Err(Failure::new(format!(
            "refusing to change the VM `{name}`: the tier only changes VMs named `{VM_PREFIX}*`"
        )))
    }
}

/// Tart on this Mac. Every call has a limit: one that is over it ends
/// with a failure that names the call and the limit.
#[derive(Clone)]
pub struct Tart {
    host: Arc<dyn Host>,
    second_tries: Arc<Mutex<Vec<String>>>,
}

impl Default for Tart {
    fn default() -> Self {
        Self::on(Arc::new(ThisMac))
    }
}

impl Tart {
    pub fn on(host: Arc<dyn Host>) -> Self {
        Self {
            host,
            second_tries: Arc::default(),
        }
    }

    pub fn clock(&self) -> &dyn Clock {
        &*self.host
    }

    /// The line of the log of macOS that says that `failure`, the
    /// failure of a start that began `time` ago, came because another
    /// program had the disk image of the VM open. An error says why the
    /// log cannot be read.
    pub fn refused_disk(
        &self,
        failure: &Failure,
        time: Duration,
    ) -> Result<Option<String>, String> {
        if is_internal_error(&failure.message) {
            self.host.refused_disk(time)
        } else {
            Ok(None)
        }
    }

    /// Keeps for the report of the run that the guest `name` is started
    /// one more time, with the line of the log that says why.
    pub fn note_second_try(&self, name: &str, line: &str) {
        if let Ok(mut tries) = self.second_tries.lock() {
            tries.push(format!("{name}: {line}"));
        }
    }

    pub fn second_tries(&self) -> Vec<String> {
        self.second_tries
            .lock()
            .map(|tries| tries.clone())
            .unwrap_or_default()
    }

    fn call(&self, arguments: &[&str], what: &str, limit: Duration) -> Result<Output, Failure> {
        self.call_printing(arguments, Printed::Kept, what, limit)
    }

    fn call_printing(
        &self,
        arguments: &[&str],
        printed: Printed,
        what: &str,
        limit: Duration,
    ) -> Result<Output, Failure> {
        self.host
            .tart(arguments, printed, limit)
            .map_err(|error| Failure::new(format!("could not start tart to {what}: {error}")))?
            .ok_or_else(|| {
                Failure::new(format!(
                    "tart could not {what}: `tart {}` did not end within {}s",
                    arguments.join(" "),
                    limit.as_secs()
                ))
            })
    }

    fn call_ok(&self, arguments: &[&str], what: &str, limit: Duration) -> Result<String, Failure> {
        let output = self.call(arguments, what, limit)?;
        if !output.status.success() {
            return Err(Failure::new(format!(
                "tart could not {what}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The installed Tart version, or why it cannot be read.
    pub fn version(&self) -> Result<(u32, u32, u32), Failure> {
        let text = self.call_ok(&["--version"], "print its version", ANSWER_LIMIT)?;
        parse_version(text.trim()).ok_or_else(|| {
            Failure::new(format!(
                "cannot read the Tart version from `{}`",
                text.trim()
            ))
        })
    }

    /// Whether the pinned image is in Tart's store. It asks for images
    /// only, so it reads no disk of a guest and needs no lock.
    pub fn image_present(&self) -> Result<bool, Failure> {
        let image = image();
        Ok(self.list_source("oci")?.iter().any(|vm| vm.name == image))
    }

    fn list_source(&self, source: &str) -> Result<Vec<Vm>, Failure> {
        let arguments = ["list", "--source", source, "--format", "json"];
        let text = self.call_ok(&arguments, "list its VMs", LIST_LIMIT)?;
        parse_list(&text)
    }

    /// Downloads the pinned image. The only call that uses the
    /// network, and only `setup` makes it.
    pub fn pull_image(&self) -> Result<(), Failure> {
        let output = self.call_printing(
            &["pull", &image()],
            Printed::Shown,
            "pull the image",
            PULL_LIMIT,
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(Failure::new("tart could not pull the image"))
        }
    }

    /// Gives a VM that never ran the display and the disk size of the
    /// tier, and a network address and a machine identifier of its own.
    /// A clone keeps both from its source. For two macOS guests that
    /// run at one time with one machine identifier, Apple documents
    /// undefined behaviour, and Tart starts them with no word about it.
    /// A VM that was saved to disk must keep what it has, because its
    /// saved state is for that machine.
    pub fn configure(&self, name: &str) -> Result<(), Failure> {
        ours(name)?;
        self.call_ok(
            &[
                "set",
                name,
                "--display",
                DISPLAY,
                "--disk-size",
                DISK_SIZE,
                "--random-mac",
                "--random-serial",
            ],
            "set the display, the disk size, and the identity of a VM",
            ANSWER_LIMIT,
        )
        .map(drop)
    }

    /// Starts a VM with no sound and no shared clipboard. Its network
    /// reaches the host only, unless `internet` asks for Tart's shared
    /// network: that is for a guest that tests what needs the
    /// Internet, such as a real cloud provider. It has no window
    /// either, unless `window` asks for Tart's own: that is for a
    /// person who wants to use a manual guest. A `detached` VM
    /// outlives the harness. What is returned lives as long as the VM
    /// runs; its output is added to `log`, so the log of a start that
    /// was tried again holds both tries.
    pub fn start(
        &self,
        name: &str,
        shares: &[Share<'_>],
        log: &Path,
        window: bool,
        internet: bool,
        detached: bool,
    ) -> Result<Box<dyn Running>, Failure> {
        ours(name)?;
        self.host
            .tart_run(
                &run_arguments(name, shares, window, internet),
                log,
                detached,
            )
            .map_err(|error| Failure::new(format!("could not start tart to run `{name}`: {error}")))
    }

    /// Runs a command in a running guest, as the logged-in user. A
    /// command that does not end within `timeout` is a failure: a
    /// guest that hangs must not hang the run.
    pub fn exec(
        &self,
        name: &str,
        arguments: &[&str],
        timeout: Duration,
    ) -> Result<Output, Failure> {
        ours(name)?;
        let call: Vec<&str> = ["exec", name]
            .into_iter()
            .chain(arguments.iter().copied())
            .collect();
        self.host
            .tart(&call, Printed::Kept, timeout)
            .map_err(|error| {
                Failure::new(format!(
                    "could not start tart to run a command in a guest: {error}"
                ))
            })?
            .ok_or_else(|| {
                Failure::new(format!(
                    "a command in the guest `{name}` did not end within {}s: {}",
                    timeout.as_secs(),
                    arguments.join(" ")
                ))
            })
    }

    /// Tells a running VM to save itself to disk. Its `tart run` ends
    /// when that is done.
    pub fn suspend(&self, name: &str) -> Result<(), Failure> {
        ours(name)?;
        self.call_ok(&["suspend", name], "suspend a VM", CHANGE_LIMIT)
            .map(drop)
    }

    /// Gives a VM that does not run another name. A name that a VM
    /// already has is refused.
    pub fn rename(&self, name: &str, new_name: &str) -> Result<(), Failure> {
        ours(name)?;
        ours(new_name)?;
        self.call_ok(&["rename", name, new_name], "rename a VM", CHANGE_LIMIT)
            .map(drop)
    }

    /// Asks `probe` again and again until it says `true`, for at most
    /// `limit` on the clock of the host.
    pub fn wait_until(
        &self,
        limit: Duration,
        what: &str,
        mut probe: impl FnMut() -> bool,
    ) -> Result<(), Failure> {
        let clock = self.clock();
        let deadline = clock.now() + limit;
        while !probe() {
            if clock.now() >= deadline {
                return Err(Failure::new(format!(
                    "timed out after {}s waiting for: {what}",
                    limit.as_secs()
                )));
            }
            clock.sleep(POLL);
        }
        Ok(())
    }
}

impl Store for Tart {
    fn list(&self) -> Result<Vec<Vm>, Failure> {
        self.list_source("local")
    }

    fn is_macos(&self, name: &str) -> bool {
        self.call(
            &["get", name, "--format", "json"],
            "read a VM's configuration",
            ANSWER_LIMIT,
        )
        .ok()
        .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output.stdout).ok())
        .is_none_or(|configuration| configuration["OS"] != "linux")
    }

    fn clone_vm(&self, source: &str, name: &str) -> Result<(), Failure> {
        ours(name)?;
        self.call_ok(&["clone", source, name], "clone a VM", CHANGE_LIMIT)
            .map(drop)
    }

    fn stop(&self, name: &str) -> Result<(), Failure> {
        ours(name)?;
        self.call(
            &["stop", name, "--timeout", STOP_GRACE],
            "stop a VM",
            STOP_LIMIT,
        )
        .map(drop)
    }

    fn delete(&self, name: &str) -> Result<(), Failure> {
        ours(name)?;
        self.call_ok(&["delete", name], "delete a VM", CHANGE_LIMIT)
            .map(drop)
    }
}

pub fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split('.').map(|part| part.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

pub fn parse_list(text: &str) -> Result<Vec<Vm>, Failure> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(text)?;
    Ok(rows
        .iter()
        .map(|row| {
            let field = |name: &str| row[name].as_str().unwrap_or_default().to_string();
            Vm {
                name: field("Name"),
                source: field("Source"),
                state: field("State"),
            }
        })
        .collect())
}

/// The arguments of `tart run` for a guest. A guest has no window and
/// a host-only network unless the caller asks for the one or the
/// other, and it never has sound or a shared clipboard.
fn run_arguments(name: &str, shares: &[Share<'_>], window: bool, internet: bool) -> Vec<String> {
    let mut arguments = vec!["run".to_string(), name.to_string()];
    if !window {
        arguments.push("--no-graphics".to_string());
    }
    arguments.extend(["--no-audio", "--no-clipboard", "--suspendable"].map(String::from));
    if !internet {
        arguments.push("--net-host".to_string());
    }
    for share in shares {
        let mut spec = format!("{}:{}", share.name, share.path.display());
        if share.read_only {
            spec.push_str(":ro");
        }
        arguments.push("--dir".to_string());
        arguments.push(spec);
    }
    arguments
}

/// What Tart prints before it resumes a VM from its saved state, and
/// once the Virtualization framework has restored that state. It prints
/// neither for a VM that boots.
const RESTORES: &str = "restoring VM state";
const RESTORED: &str = "resuming VM";

/// Whether the framework restored the saved state of a VM, from
/// `text`, what its `tart run` printed. `None` while Tart did not say
/// that there is a state to restore.
pub fn is_restored(text: &str) -> Option<bool> {
    text.contains(RESTORES).then(|| text.contains(RESTORED))
}

/// The words of the error that Apple's Virtualization framework gives
/// when it cannot start a VM and does not say why.
const INTERNAL_ERROR: &str = "Internal Virtualization error";

/// Whether `text`, the output of a `tart run` that ended, shows the
/// internal error of the Virtualization framework. A start ends with it
/// when another program has the disk image of the VM open, and the text
/// does not say so: the log of macOS does.
fn is_internal_error(text: &str) -> bool {
    text.contains(INTERNAL_ERROR)
}

/// What Tart prints when the framework refuses a start because the Mac
/// runs as many macOS guests as Apple permits, and how the error of
/// the framework itself starts (`VZError.Code.virtualMachineLimitExceeded`).
const OVER_LIMIT: [&str; 2] = [
    "The number of VMs exceeds the system limit",
    "Domain=VZErrorDomain Code=6 ",
];

/// Whether `text`, the output of a `tart run` that ended, says that
/// the Mac runs as many macOS guests as Apple permits. It is another
/// error than the internal one, and the same start fails again until a
/// guest stops.
pub fn is_over_limit(text: &str) -> bool {
    OVER_LIMIT.iter().any(|words| text.contains(words))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::stand_in::Mac;

    #[test]
    fn a_vm_without_the_prefix_is_never_changed() {
        for name in [
            "",
            "vapor-vm-",
            "macos",
            "ghcr.io/cirruslabs/macos-golden-gate-base",
        ] {
            assert!(ours(name).is_err(), "`{name}` must be refused");
        }
        assert!(ours("vapor-vm-run-1").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_vm_of_someone_else_is_refused_before_tart_starts() {
        let mac = Mac::new(Path::new("/no/lock"));
        mac.add("my-own-vm", "local", "running");
        let tart = Tart::on(Arc::new(mac.clone()));
        let name = "my-own-vm";
        assert!(tart.clone_vm(name, name).is_err());
        assert!(tart.configure(name).is_err());
        assert!(tart.exec(name, &["true"], Duration::from_secs(1)).is_err());
        assert!(tart.suspend(name).is_err());
        assert!(tart.rename(name, "vapor-vm-x-1").is_err());
        assert!(tart.rename("vapor-vm-x-1", name).is_err());
        assert!(tart.stop(name).is_err());
        assert!(tart.delete(name).is_err());
        for call in [
            "clone", "set", "exec", "suspend", "rename", "stop", "delete",
        ] {
            assert!(mac.calls(call).is_empty(), "`tart {call}` started");
        }
    }

    /// One call of Tart, with nothing of its result but the failure.
    #[cfg(unix)]
    type AnyCall = fn(&Tart) -> Option<Failure>;

    #[cfg(unix)]
    #[test]
    fn every_call_ends_at_its_limit_with_a_failure_that_names_both() {
        const NAME: &str = "vapor-vm-x-run-1-shared";
        let calls: [(&'static str, u64, AnyCall); 10] = [
            ("--version", 30, |tart| tart.version().err()),
            ("list", 60, |tart| tart.list().err()),
            ("set", 30, |tart| tart.configure(NAME).err()),
            ("clone", 60, |tart| tart.clone_vm("source", NAME).err()),
            ("rename", 60, |tart| tart.rename(NAME, "vapor-vm-x-2").err()),
            ("suspend", 60, |tart| tart.suspend(NAME).err()),
            ("delete", 60, |tart| tart.delete(NAME).err()),
            ("stop", 45, |tart| tart.stop(NAME).err()),
            ("pull", 21_600, |tart| tart.pull_image().err()),
            ("exec", 7, |tart| {
                tart.exec(NAME, &["true"], Duration::from_secs(7)).err()
            }),
        ];
        for (name, seconds, call) in calls {
            let mac = Mac::new(Path::new("/no/lock"));
            mac.hang(Some(name));
            let failure = call(&Tart::on(Arc::new(mac.clone())))
                .unwrap_or_else(|| panic!("`tart {name}` has no limit"));
            assert_eq!(mac.passed(), Duration::from_secs(seconds), "{failure}");
            let says = failure.message;
            assert!(
                says.contains(&format!("did not end within {seconds}s")),
                "{says}"
            );
            if name == "exec" {
                assert!(
                    says.contains(&format!("a command in the guest `{NAME}`")),
                    "{says}"
                );
            } else {
                assert!(says.contains(&format!("`tart {name}")), "{says}");
            }
        }

        // With no answer about a VM it counts for Apple's limit.
        let mac = Mac::new(Path::new("/no/lock"));
        mac.hang(Some("get"));
        assert!(Tart::on(Arc::new(mac.clone())).is_macos("my-own-vm"));
        assert_eq!(mac.passed(), Duration::from_secs(30));
    }

    #[test]
    fn what_tart_prints_says_when_a_saved_guest_is_restored() {
        // As Tart 2.42 printed it.
        assert_eq!(
            is_restored("restoring VM state from a snapshot...\n"),
            Some(false)
        );
        assert_eq!(
            is_restored("restoring VM state from a snapshot...\nresuming VM...\n"),
            Some(true)
        );
        assert_eq!(is_restored(""), None);
    }

    #[test]
    fn the_list_tells_our_clones_from_images_and_other_vms() {
        let list = parse_list(
            r#"[
              {"Name":"vapor-vm-run-1","Source":"local","State":"running","Running":true},
              {"Name":"my-own-vm","Source":"local","State":"stopped","Running":false},
              {"Name":"ghcr.io/x/y@sha256:1","Source":"OCI","State":"stopped","Running":false}
            ]"#,
        )
        .expect("the list parses");
        assert_eq!(list.len(), 3);
        assert!(list[0].is_ours() && list[0].is_running());
        assert!(!list[1].is_ours() && !list[1].is_running());
        assert!(!list[2].is_ours());
    }

    #[test]
    fn a_guest_is_offline_and_has_no_window_unless_asked() {
        let stage = Path::new("/stage");
        let shares = [Share {
            name: "stage",
            path: stage,
            read_only: true,
        }];
        let has = |arguments: &[String], flag: &str| arguments.iter().any(|a| a == flag);

        // What a run of the suite starts.
        let run = run_arguments("vapor-vm-x-run-1-shared", &shares, false, false);
        assert!(has(&run, "--net-host") && has(&run, "--no-graphics"));
        assert!(has(&run, "--no-audio") && has(&run, "--no-clipboard"));
        assert!(has(&run, "stage:/stage:ro"));

        // Each option lifts its own limit and no other.
        let window = run_arguments("vapor-vm-x-manual-1", &shares, true, false);
        assert!(has(&window, "--net-host") && !has(&window, "--no-graphics"));
        let internet = run_arguments("vapor-vm-x-manual-1", &shares, false, true);
        assert!(!has(&internet, "--net-host") && has(&internet, "--no-graphics"));
        assert!(has(&internet, "--no-audio") && has(&internet, "--no-clipboard"));
    }

    #[test]
    fn the_internal_error_of_the_virtualization_framework_is_told_from_other_ends() {
        // As Tart 2.42 printed it for a guest that did not resume.
        assert!(is_internal_error(
            "Error Domain=VZErrorDomain Code=1 \"The virtual machine failed to start.\" UserInfo={NSLocalizedFailure=Internal Virtualization error., NSLocalizedFailureReason=The virtual machine failed to start.}"
        ));
        assert!(!is_internal_error(
            "Error: VM \"vapor-vm-x-run-1-shared\" is already running!"
        ));
        assert!(!is_internal_error(""));
    }

    #[test]
    fn the_limit_of_apple_is_told_from_the_internal_error() {
        const INTERNAL: &str = "Error Domain=VZErrorDomain Code=1 \"The virtual machine failed to start.\" UserInfo={NSLocalizedFailure=Internal Virtualization error., NSLocalizedFailureReason=The virtual machine failed to start.}";
        for limit in [
            // From the source of Tart 2.42.
            "Error: The number of VMs exceeds the system limit (other running VMs: my-own-vm, my-second-vm)",
            // The domain and the code from Apple's headers.
            "Error Domain=VZErrorDomain Code=6 \"(null)\"",
        ] {
            assert!(is_over_limit(limit), "{limit}");
            assert!(!is_internal_error(limit), "{limit}");
        }
        assert!(!is_over_limit(INTERNAL));
        // Another code that starts with the same digit.
        assert!(!is_over_limit("Error Domain=VZErrorDomain Code=60 \"\""));
        assert!(!is_over_limit(""));
    }

    #[test]
    fn versions_parse_and_compare() {
        assert_eq!(parse_version("2.42.0"), Some((2, 42, 0)));
        assert_eq!(parse_version("2.33"), None);
        assert!(parse_version("2.42.0").expect("parses") >= MIN_TART_VERSION);
        assert!((2, 32, 9) < MIN_TART_VERSION);
    }
}
