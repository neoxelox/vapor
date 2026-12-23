//! Whether this machine is a virtual Mac, for the tests and the tools
//! that change the machine that they run on: they attach disk images,
//! install launchd jobs, or remove the installed app. A virtual machine
//! can be thrown away and the Mac of a contributor cannot, so all of
//! them ask here, and nothing sets the answer from outside.

/// Why this machine is no virtual Mac, or `None` for one, such as a
/// guest of Tier VM or a GitHub-hosted macOS runner.
pub fn refusal() -> Option<String> {
    let os = std::env::consts::OS;
    let (hypervisor, model) = if os == "macos" {
        (sysctl("kern.hv_vmm_present"), sysctl("hw.model"))
    } else {
        (None, None)
    };
    judge(os, hypervisor.as_deref(), model.as_deref())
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
    let output = std::process::Command::new("/usr/sbin/sysctl")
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
    use super::judge;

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
}
