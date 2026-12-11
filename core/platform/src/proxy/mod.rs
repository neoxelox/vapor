//! The HTTPS proxy the system is set to use.
//!
//! A network that sends web traffic through a proxy sets one in the
//! network settings of the OS, not in the environment of a background
//! job. The daemon reads it here, so a provider that talks HTTPS
//! reaches its cloud on such a network.
//!
//! macOS reads the proxies of the current network (`macos.rs`): a proxy
//! with a fixed address, or a proxy auto-configuration script, which
//! the system runs for the caller. With automatic proxy discovery on
//! (WPAD), macOS finds the address of the script itself and reports it
//! as a discovered one. Linux has no one place for a proxy: a
//! desktop keeps it in its own settings store, and a server in the
//! environment of the service, which the HTTP transport reads on every
//! OS. So the Linux implementation reports none. Windows (WinHTTP) is
//! not a shipping surface yet and reports none as well.

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeProxySettings;

#[cfg(not(target_os = "macos"))]
mod none;
#[cfg(not(target_os = "macos"))]
pub use none::NativeProxySettings;

/// What the network settings of the system name for HTTPS requests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HttpsProxy {
    /// No proxy: requests go directly.
    #[default]
    None,
    /// One proxy with a fixed address.
    Fixed(SystemProxy),
    /// A proxy auto-configuration script names the proxy of each
    /// request.
    Script(ProxyScript),
}

/// A proxy with a fixed address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProxy {
    pub host: String,
    pub port: u16,
    /// Hosts that are reached with no proxy: a full host name, or a
    /// suffix written as `*.example.com` or `.example.com`.
    pub bypass: Vec<String>,
}

impl SystemProxy {
    /// Whether `host` is reached through the proxy.
    pub fn applies_to(&self, host: &str) -> bool {
        !bypasses(&self.bypass, host)
    }
}

/// A proxy auto-configuration script, as the settings name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyScript {
    pub source: ScriptSource,
    /// Hosts that are reached with no proxy, before the script runs.
    pub bypass: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptSource {
    /// The address that the user or an administrator set.
    Url(String),
    /// The address that automatic proxy discovery gave. The system can
    /// name one on a network that has no script, so an address with
    /// nothing behind it is a healthy state.
    Discovered(String),
    /// The text of the script, held in the settings.
    Text(String),
}

impl ScriptSource {
    /// Whether automatic proxy discovery gave it, not the user.
    pub fn is_discovered(&self) -> bool {
        matches!(self, Self::Discovered(_))
    }
}

/// What a script answered for one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptAnswer {
    /// The routes the script names, the first choice first.
    Routes(Vec<ScriptRoute>),
    /// The script or the system failed, in words. The system ends a
    /// script that runs too long with a failure.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptRoute {
    Direct,
    /// A proxy that opens a tunnel on a plain HTTP request.
    Proxy {
        host: String,
        port: u16,
    },
    /// A kind of proxy that an HTTP client reaches some other way, such
    /// as SOCKS, by its name.
    Other(String),
}

/// Whether one of the bypass rules names `host`. A rule is a full host
/// name, or a suffix written as `*.example.com` or `.example.com`; the
/// suffix also names `example.com` itself. An address range in a rule
/// is not read: a cloud API is reached by its name.
pub fn bypasses(rules: &[String], host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    rules.iter().any(|rule| {
        let rule = rule.trim().trim_end_matches('.').to_ascii_lowercase();
        let suffix = rule
            .strip_prefix("*.")
            .or_else(|| rule.strip_prefix('.'))
            .filter(|suffix| !suffix.is_empty());
        match suffix {
            Some(suffix) => {
                host == suffix
                    || host
                        .strip_suffix(suffix)
                        .is_some_and(|start| start.ends_with('.'))
            }
            None => rule == "*" || (!rule.is_empty() && host == rule),
        }
    })
}

pub trait ProxySettings: Send + Sync {
    /// The proxy for HTTPS requests on the network of now. Read again
    /// by the caller when it wants the setting of now: a device moves
    /// between networks.
    fn https_proxy(&self) -> HttpsProxy;

    /// Starts the proxy auto-configuration script `script` for the
    /// request `https://<host>/`. Its answer arrives on the receiver,
    /// late too: the run stays open until the system answers. Nothing
    /// here stops a script that the system runs, so the caller bounds
    /// how often it starts one.
    fn run_script(&self, script: &str, host: &str) -> Receiver<ScriptAnswer>;
}

type Runner = Box<dyn Fn(&str, &str) -> Option<ScriptAnswer> + Send + Sync>;

/// A setting that the caller fixes, and a script runner that it gives:
/// the fake for tests, and the settings of a host with none to read.
pub struct FixedProxySettings {
    setting: Mutex<HttpsProxy>,
    runner: Runner,
    /// The runs that the runner held open, which [`Self::answer_held`]
    /// answers late.
    held: Mutex<Vec<Sender<ScriptAnswer>>>,
}

impl FixedProxySettings {
    /// Settings that name `setting`, where every script run fails.
    pub fn new(setting: HttpsProxy) -> Self {
        Self {
            setting: Mutex::new(setting),
            runner: Box::new(|_, _| Some(ScriptAnswer::Failed("no script runs here".to_string()))),
            held: Mutex::new(Vec::new()),
        }
    }

    /// The same settings, where `runner` answers each run of a script
    /// for a host, or holds it open with `None`.
    pub fn with_runner(
        self,
        runner: impl Fn(&str, &str) -> Option<ScriptAnswer> + Send + Sync + 'static,
    ) -> Self {
        Self {
            runner: Box::new(runner),
            ..self
        }
    }

    /// Answers every run that the runner held open, as a system that
    /// answers late does.
    pub fn answer_held(&self, answer: &ScriptAnswer) {
        for run in self
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
        {
            let _ = run.send(answer.clone());
        }
    }

    /// Names another setting from now on, as a device on another
    /// network does.
    pub fn set(&self, setting: HttpsProxy) {
        *self
            .setting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = setting;
    }
}

impl std::fmt::Debug for FixedProxySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedProxySettings")
            .field("setting", &self.https_proxy())
            .finish_non_exhaustive()
    }
}

impl ProxySettings for FixedProxySettings {
    fn https_proxy(&self) -> HttpsProxy {
        self.setting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn run_script(&self, script: &str, host: &str) -> Receiver<ScriptAnswer> {
        let (answer, answers) = mpsc::channel();
        match (self.runner)(script, host) {
            Some(now) => {
                let _ = answer.send(now);
            }
            None => self
                .held
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(answer),
        }
        answers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script of straight code, which answers at once. No test runs
    /// a script that loops or waits: the system runs it in a process of
    /// its own, which nothing here can stop.
    const STRAIGHT_SCRIPT: &str =
        "function FindProxyForURL(url, host) { return \"PROXY 10.0.0.1:3128; DIRECT\"; }";

    /// What every implementation holds to: a proxy that is reported has
    /// an address a client can connect to, a script that is reported
    /// has a source, and a script of straight code gets its answer from
    /// an implementation that runs scripts. The answer ends the wait, so
    /// its bound costs a healthy run nothing: it is for a loaded machine.
    fn exercise_contract(settings: &dyn ProxySettings, runs_scripts: bool) {
        for _ in 0..2 {
            match settings.https_proxy() {
                HttpsProxy::None => {}
                HttpsProxy::Fixed(proxy) => {
                    assert!(!proxy.host.trim().is_empty(), "{proxy:?}");
                    assert_ne!(proxy.port, 0, "{proxy:?}");
                }
                HttpsProxy::Script(script) => match &script.source {
                    ScriptSource::Url(url) | ScriptSource::Discovered(url) => {
                        assert!(!url.trim().is_empty())
                    }
                    ScriptSource::Text(text) => assert!(!text.trim().is_empty()),
                },
            }
        }
        let answer = settings
            .run_script(STRAIGHT_SCRIPT, "cloud.test")
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("a script of straight code gets an answer");
        if runs_scripts {
            assert_eq!(
                answer,
                ScriptAnswer::Routes(vec![
                    ScriptRoute::Proxy {
                        host: "10.0.0.1".to_string(),
                        port: 3128,
                    },
                    ScriptRoute::Direct,
                ])
            );
        } else {
            assert!(matches!(answer, ScriptAnswer::Failed(_)), "{answer:?}");
        }
    }

    #[test]
    fn the_fixed_settings_satisfy_the_contract() {
        exercise_contract(&FixedProxySettings::new(HttpsProxy::None), false);
        let settings = FixedProxySettings::new(HttpsProxy::Fixed(SystemProxy {
            host: "proxy.example".to_string(),
            port: 3128,
            bypass: Vec::new(),
        }))
        .with_runner(|_, _| {
            Some(ScriptAnswer::Routes(vec![
                ScriptRoute::Proxy {
                    host: "10.0.0.1".to_string(),
                    port: 3128,
                },
                ScriptRoute::Direct,
            ]))
        });
        exercise_contract(&settings, true);
        for source in [ScriptSource::Url, ScriptSource::Discovered] {
            settings.set(HttpsProxy::Script(ProxyScript {
                source: source("http://wpad.example/proxy.pac".to_string()),
                bypass: Vec::new(),
            }));
            exercise_contract(&settings, true);
        }
    }

    /// The native settings of this host, whatever they say today.
    #[test]
    fn the_native_settings_satisfy_the_contract() {
        exercise_contract(
            &NativeProxySettings::for_current_host(),
            cfg!(target_os = "macos"),
        );
    }

    #[test]
    fn a_bypass_rule_names_a_host_or_every_host_under_a_suffix() {
        let rules: Vec<String> = ["*.local", ".corp.example", "intranet", "169.254/16"]
            .iter()
            .map(|rule| rule.to_string())
            .collect();
        for through_no_proxy in [
            "printer.local",
            "LOCAL",
            "git.corp.example",
            "corp.example.",
            "intranet",
        ] {
            assert!(bypasses(&rules, through_no_proxy), "{through_no_proxy}");
        }
        for through_the_proxy in [
            "www.googleapis.com",
            "notlocal",
            "mylocal",
            "xcorp.example",
            "intranet.example",
        ] {
            assert!(!bypasses(&rules, through_the_proxy), "{through_the_proxy}");
        }
        assert!(bypasses(&["*".to_string()], "anything.example"));
        let proxy = SystemProxy {
            host: "proxy.example".to_string(),
            port: 8080,
            bypass: rules,
        };
        assert!(proxy.applies_to("oauth2.googleapis.com"));
        assert!(!proxy.applies_to("nas.local"));
    }
}
