//! Whether this machine is a virtual one, for the tests and the tools
//! that change the machine that they run on: they attach disk images,
//! install login jobs, or remove the installed app. A virtual machine
//! can be thrown away and the machine of a contributor cannot, so all of
//! them ask here, and nothing sets the answer from outside.

use std::ffi::OsStr;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

/// Why this machine is no virtual one, or `None` for a virtual Mac and
/// for a Linux in a virtual machine, such as a GitHub-hosted runner.
pub fn machine_refusal() -> Option<String> {
    if std::env::consts::OS == "linux" {
        judge_linux(
            detected("--container").as_deref(),
            detected("--vm").as_deref(),
        )
    } else {
        refusal()
    }
}

/// `container` and `vm` are the words that `systemd-detect-virt` prints
/// for the two questions: a name, or `none`. A container refuses, also in
/// a virtual machine: it has the kernel of its host, and it can be the
/// place where a person works. WSL counts as one. A machine that gives no
/// answer refuses.
fn judge_linux(container: Option<&str>, vm: Option<&str>) -> Option<String> {
    let said = |answer: Option<&str>| {
        answer
            .map(|word| word.trim().to_string())
            .filter(|word| !word.is_empty())
    };
    let (Some(container), Some(vm)) = (said(container), said(vm)) else {
        return Some("`systemd-detect-virt` does not say what this Linux machine is".to_string());
    };
    if container != "none" {
        return Some(format!("this Linux is a container ({container})"));
    }
    (vm == "none").then(|| "this Linux machine is not a virtual machine".to_string())
}

fn detected(kind: &str) -> Option<String> {
    // It exits with an error for `none`, so only its word counts.
    let output = Command::new("systemd-detect-virt")
        .arg(kind)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Why this machine is no virtual Mac, or `None` for one, such as a
/// guest of Tier VM or a GitHub-hosted macOS runner.
///
/// The kernel is asked one time in each process, because a machine does not
/// change. So a tool that asks before it has a second thread starts no
/// program here later, next to the daemons that its threads start.
pub fn refusal() -> Option<String> {
    static ANSWER: OnceLock<Option<String>> = OnceLock::new();
    let ask = || {
        let os = std::env::consts::OS;
        let (hypervisor, model) = if os == "macos" {
            (sysctl("kern.hv_vmm_present"), sysctl("hw.model"))
        } else {
            (None, None)
        };
        judge(os, hypervisor.as_deref(), model.as_deref())
    };
    ANSWER.get_or_init(ask).clone()
}

/// Runs `hdiutil` one time, in a virtual Mac only, and gives what it printed.
/// The error is the message of macOS.
pub fn hdiutil(arguments: &[&OsStr]) -> Result<String, String> {
    if let Some(reason) = refusal() {
        return Err(format!("a disk image needs a virtual Mac, and {reason}"));
    }
    let done = Command::new("hdiutil")
        .args(arguments)
        .output()
        .map_err(|error| format!("hdiutil did not start: {error}"))?;
    if done.status.success() {
        return Ok(String::from_utf8_lossy(&done.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&done.stderr);
    Err(format!("hdiutil {arguments:?}: {}", said.trim()))
}

/// Detaches the disk `device`. Another program of macOS can hold a disk for a
/// moment, a new one above all, so a refusal gets ten more tries in five
/// seconds, the last one by force. Only a detach may be tried again: a refused
/// attach can leave the disk there with no volume.
pub fn detach_disk(device: &str) -> Result<(), String> {
    for _ in 0..10 {
        if hdiutil(&["detach".as_ref(), device.as_ref()]).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    hdiutil(&["detach".as_ref(), "-force".as_ref(), device.as_ref()]).map(drop)
}

/// `hypervisor` is `kern.hv_vmm_present`, which the kernel sets to 1
/// when it runs under a hypervisor, and `model` is `hw.model`, which
/// Apple's virtualization framework gives as `VirtualMac<n>,<m>`. A Mac
/// that a person works on reads 0 and a model such as `Mac14,9`. A
/// value that cannot be read refuses.
fn judge(os: &str, hypervisor: Option<&str>, model: Option<&str>) -> Option<String> {
    if os != "macos" {
        return Some(format!("this machine runs {os}"));
    }
    if hypervisor.map(str::trim) != Some("1") {
        return Some(format!(
            "this Mac is not a virtual machine (kern.hv_vmm_present is {})",
            hypervisor.map_or("unreadable", str::trim)
        ));
    }
    let model = model.map(str::trim).unwrap_or_default();
    if !model.starts_with("VirtualMac") {
        return Some(format!(
            "this Mac is not a virtual Mac (hw.model is `{model}`)"
        ));
    }
    None
}

fn sysctl(name: &str) -> Option<String> {
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::{hdiutil, judge, judge_linux, refusal};

    #[test]
    fn a_machine_that_is_no_virtual_mac_runs_no_hdiutil() {
        let Some(reason) = refusal() else {
            return;
        };
        let said = hdiutil(&["info".as_ref()]).expect_err("refused");
        assert!(said.contains(&reason), "{said}");
    }

    #[test]
    fn only_a_virtual_mac_is_one() {
        assert_eq!(judge("macos", Some("1\n"), Some("VirtualMac2,1\n")), None);
        // A Mac that a person works on.
        let host = judge("macos", Some("0\n"), Some("Mac14,9\n")).expect("refused");
        assert!(host.contains("not a virtual machine"), "{host}");
        // A value that cannot be read refuses too.
        assert!(judge("macos", None, Some("VirtualMac2,1")).is_some());
        assert!(judge("macos", Some("1"), None).is_some());
        // A hypervisor flag on hardware that is not a virtual Mac.
        assert!(judge("macos", Some("1"), Some("Mac14,9")).is_some());
        assert!(judge("linux", Some("1"), Some("VirtualMac2,1")).is_some());
    }

    #[test]
    fn only_a_linux_in_a_virtual_machine_and_in_no_container_is_one() {
        for vm in ["microsoft\n", "kvm\n", "apple\n"] {
            assert_eq!(judge_linux(Some("none\n"), Some(vm)), None, "{vm}");
        }
        for (container, vm) in [
            (Some("none\n"), Some("none\n")),
            // A container on the machine of a person, and one in the
            // virtual machine that Docker has on a Mac.
            (Some("podman\n"), Some("none\n")),
            (Some("docker\n"), Some("apple\n")),
            (Some("wsl\n"), Some("microsoft\n")),
            (None, Some("kvm\n")),
            (Some("none\n"), None),
            (Some(""), Some("")),
        ] {
            assert!(judge_linux(container, vm).is_some(), "{container:?} {vm:?}");
        }
    }
}
