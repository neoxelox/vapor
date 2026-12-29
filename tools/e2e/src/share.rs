//! A network share: a folder that this machine serves to itself over SMB
//! or NFS, and mounts like the share of another machine. What a scenario
//! does in the served folder is what another device does there: the system
//! tells the mounted side nothing about it.
//!
//! The server, its account, and the mount change the machine outside the
//! sandbox, so all of it happens in a virtual Mac only, and never on the
//! machine of a contributor.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::Failure;
use crate::diskimage::{run, sudo};

/// The account that the SMB client signs in with. Its password is no
/// secret: the account is made for one run on a machine that goes.
const ACCOUNT: &str = "vapore2e";
const PASSWORD: &str = "vapor-e2e";
const EXPORTS: &str = "/etc/exports";
const SMB_SERVER: &str = "system/com.apple.smbd";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Protocol {
    Smb,
    Nfs,
}

/// The servers and their settings are the ones of the whole machine, and
/// scenarios run side by side. So a share that comes or goes changes the
/// settings of a server while no other one does, and it stops no server that
/// runs: that would take every other share away.
#[derive(Debug)]
struct Servers {
    /// Whether this run gave the SMB server its account. The server starts
    /// again after that, one time in a run.
    smb_has_its_account: bool,
    /// How many shares this run made.
    shares: usize,
}

static SERVERS: Mutex<Servers> = Mutex::new(Servers {
    smb_has_its_account: false,
    shares: 0,
});

fn servers() -> MutexGuard<'static, Servers> {
    // The account counts only after the start, so a scenario that panicked
    // spoiled nothing.
    SERVERS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
pub struct Share {
    protocol: Protocol,
    name: String,
    /// The folder on the server.
    pub served: PathBuf,
    /// The same folder as this device has it.
    pub mounted: PathBuf,
    /// And as one more device has it.
    second: Option<PathBuf>,
}

impl Share {
    /// Why this machine serves no folder, or `None` where it does.
    pub fn blocker() -> Option<String> {
        if !cfg!(target_os = "macos") {
            return Some("only macOS serves the shares of the harness".to_string());
        }
        if let Some(reason) = vapor_virtual_mac::machine_refusal() {
            return Some(format!(
                "a share is served in a virtual machine only, and {reason}"
            ));
        }
        sudo(&["true"])
            .is_err()
            .then(|| "a share needs `sudo`, and `sudo` asks for a password here".to_string())
    }

    /// Serves a new folder and mounts it under `directory`.
    pub fn create(directory: &Path, protocol: Protocol) -> Result<Self, Failure> {
        // Here too, for a caller that did not ask for the need.
        if let Some(refusal) = Self::blocker() {
            return Err(Failure::new(refusal));
        }
        let kind = match protocol {
            Protocol::Smb => "smb",
            Protocol::Nfs => "nfs",
        };
        let number = {
            let mut servers = servers();
            servers.shares += 1;
            servers.shares
        };
        let name = format!("vapor-e2e-{kind}-{}-{number}", std::process::id());
        let share = Self {
            protocol,
            // The servers refuse a folder under a home.
            served: Path::new("/private/var").join(&name),
            mounted: directory.join(format!("{kind}-mnt")),
            second: None,
            name,
        };
        let served = share.served.display().to_string();
        sudo(&["mkdir", "-p", &served])?;
        // What one side makes, the other side can change.
        sudo(&["chmod", "777", &served])?;
        sudo(&[
            "chmod",
            "+a",
            "everyone allow list,search,read,write,append,delete,delete_child,add_file,\
             add_subdirectory,readattr,writeattr,readextattr,writeextattr,readsecurity,\
             file_inherit,directory_inherit",
            &served,
        ])?;
        match protocol {
            Protocol::Smb => share.serve_over_smb(&served)?,
            Protocol::Nfs => share.serve_over_nfs(&served)?,
        }
        share.mount()?;
        Ok(share)
    }

    fn serve_over_smb(&self, served: &str) -> Result<(), Failure> {
        let mut servers = servers();
        if !servers.smb_has_its_account {
            give_smb_its_account()?;
            servers.smb_has_its_account = true;
        }
        sudo(&[
            "sharing", "-a", served, "-S", &self.name, "-n", &self.name, "-s", "001", "-g", "000",
        ])?;
        // The server can end when the last share goes. This starts it then, and
        // leaves one that runs alone.
        sudo(&["launchctl", "kickstart", SMB_SERVER]).map(drop)
    }

    fn serve_over_nfs(&self, served: &str) -> Result<(), Failure> {
        let _servers = servers();
        let user = run(Command::new("id").arg("-un"))?;
        let line = format!("{served} -mapall={}:staff localhost 127.0.0.1", user.trim());
        sudo(&["sh", "-c", &format!("printf '%s\\n' '{line}' >> {EXPORTS}")])?;
        let is_served = (|| {
            sudo(&["nfsd", "checkexports"])?;
            sudo(&["nfsd", "enable"])?;
            // Fails when it runs already.
            let _ = sudo(&["nfsd", "start"]);
            sudo(&["nfsd", "update"])
        })();
        if is_served.is_err() {
            // Before another share reads the file.
            self.leave_the_exports();
        }
        is_served.map(drop)
    }

    /// Takes the line of this share out of the file of the NFS server.
    fn leave_the_exports(&self) {
        let _ = sudo(&["sed", "-i", "", &format!("/{} /d", self.name), EXPORTS]);
    }

    /// Mounts the share, as a user who connects to it.
    pub fn mount(&self) -> Result<(), Failure> {
        self.mount_at(&self.mounted, "127.0.0.1")
    }

    /// The folder for one more device: a second mount, which shares no
    /// answer of the server with the first. macOS mounts an SMB share one
    /// time for each address of the server, so this one has another address.
    pub fn for_a_second_device(&mut self) -> Result<PathBuf, Failure> {
        let second = self.mounted.with_extension("2");
        self.mount_at(&second, "[::1]")?;
        self.second = Some(second.clone());
        Ok(second)
    }

    fn mount_at(&self, place: &Path, smb_server: &str) -> Result<(), Failure> {
        std::fs::create_dir_all(place)?;
        let mut last = Failure::new("no try to mount the share");
        // The server needs a moment after its start.
        for _ in 0..20 {
            let tried = match self.protocol {
                Protocol::Smb => run(Command::new("mount_smbfs")
                    .arg("-N")
                    .arg(format!("//{ACCOUNT}:{PASSWORD}@{smb_server}/{}", self.name))
                    .arg(place)),
                Protocol::Nfs => sudo(&[
                    "mount",
                    "-t",
                    "nfs",
                    "-o",
                    "vers=3,resvport,nolocks,soft,timeo=100",
                    &format!("127.0.0.1:{}", self.served.display()),
                    &place.display().to_string(),
                ]),
            };
            match tried {
                Ok(_) => return Ok(()),
                Err(failure) => last = failure,
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(last)
    }

    /// Takes the share away, also with files open on it: a network that is
    /// lost, or a server that is switched off.
    pub fn leave(&self) -> Result<(), Failure> {
        sudo(&["umount", "-f", &self.mounted.display().to_string()]).map(drop)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        if let Some(second) = &self.second {
            let _ = sudo(&["umount", "-f", &second.display().to_string()]);
            let _ = vapor_platform::fs_ops::remove_empty_folder(second);
        }
        let _ = self.leave();
        let _ = vapor_platform::fs_ops::remove_empty_folder(&self.mounted);
        // The settings of the servers, one change at a time.
        let _servers = servers();
        match self.protocol {
            Protocol::Smb => {
                let _ = sudo(&["sharing", "-r", &self.name]);
            }
            Protocol::Nfs => {
                self.leave_the_exports();
                let _ = sudo(&["nfsd", "update"]);
            }
        }
        let _ = sudo(&["rm", "-rf", &self.served.display().to_string()]);
    }
}

/// Makes the account that the client signs in with, and starts the SMB server
/// again, so that it knows the account.
fn give_smb_its_account() -> Result<(), Failure> {
    let home = format!("/Users/{ACCOUNT}");
    if run(Command::new("dscl").args([".", "-read", &home])).is_err() {
        sudo(&[
            "sysadminctl",
            "-addUser",
            ACCOUNT,
            "-password",
            PASSWORD,
            "-home",
            "/var/empty",
        ])?;
    }
    // The server takes a password only with this hash of it, which the
    // next change of the password writes.
    sudo(&["pwpolicy", "-u", ACCOUNT, "-sethashtypes", "SMB-NT", "on"])?;
    sudo(&["dscl", ".", "-passwd", &home, PASSWORD])?;
    sudo(&["launchctl", "enable", SMB_SERVER])?;
    // Fails when it is loaded already.
    let _ = sudo(&[
        "launchctl",
        "bootstrap",
        "system",
        "/System/Library/LaunchDaemons/com.apple.smbd.plist",
    ]);
    sudo(&["launchctl", "kickstart", "-k", SMB_SERVER]).map(drop)
}
