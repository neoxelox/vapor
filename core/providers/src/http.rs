//! Injectable blocking HTTP transport.
//!
//! Cloud providers perform their network I/O through this seam so the
//! whole provider stack is testable offline (`AGENTS.md §9.1`: never
//! contact the real Internet in tests). Production uses the
//! `ureq`-backed [`NativeHttpTransport`]; tests script a
//! `ScriptedHttpTransport`, which a build has only for its tests.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use vapor_platform::{
    HttpsProxy, ProxyScript, ProxySettings, ScriptAnswer, ScriptRoute, ScriptSource,
};
use vapor_shared::constants;

use crate::logging;

#[derive(Clone)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    /// Header names are matched case-insensitively by transports.
    pub headers: Vec<(String, String)>,
    /// Shared, so a request that is sent again is not copied.
    pub body: std::sync::Arc<Vec<u8>>,
}

impl std::fmt::Debug for HttpRequest {
    // Manual impl so a stray `{request:?}` (error path, panic payload)
    // cannot leak an `Authorization: Bearer <token>` header or an OAuth
    // secret in the body: the logging redaction layer would not catch a
    // Debug payload on stderr.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| {
                let lower = name.to_ascii_lowercase();
                let redact = lower.contains("authorization")
                    || lower.contains("token")
                    || lower.contains("secret")
                    || lower.contains("cookie");
                (
                    name.as_str(),
                    if redact { "[REDACTED]" } else { value.as_str() },
                )
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body_len", &self.body.len())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Transport-level failure (DNS, TCP, TLS, timeouts). HTTP error
/// statuses are NOT transport errors: they come back as responses so
/// providers can classify them.
#[derive(Debug)]
pub struct HttpTransportError {
    pub message: String,
    /// What failed, in fixed words that hold no part of the request:
    /// the kind of the `ureq` error, or the step of the answer that
    /// failed. A line of the log names a failed request by it.
    pub class: String,
    /// The request cannot go out until someone acts: a proxy that asks
    /// for a sign-in, a proxy setting or an address that is not valid,
    /// a header that cannot be sent. It is tried again all the same.
    pub lasting: bool,
}

impl HttpTransportError {
    fn new(class: &str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            class: class.to_string(),
            lasting: false,
        }
    }

    /// The provider error of a request that did not get through:
    /// transient, as every transport failure is, and lasting when its
    /// cause is.
    pub(crate) fn provider_error(&self, context: &str) -> crate::ProviderError {
        crate::ProviderError {
            lasting: self.lasting,
            unanswered: true,
            ..crate::ProviderError::transient(format!("{context}: {}", self.message))
        }
    }
}

pub trait HttpTransport: Send + Sync {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError>;

    /// [`Self::execute`], but an answer that came from another server than the
    /// one of the request is an error: a server can send a request on.
    fn execute_there(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        self.execute(request)
    }
}

/// Production transport over `ureq` (blocking, rustls).
///
/// It trusts the certificate authorities that ship with Vapor and the
/// ones the system trusts, so it works on a network that inspects TLS
/// with an authority of its own. After a certificate of an unknown
/// issuer it reads the ones of the system again, at most once each
/// [`constants::provider::HTTP_ROOTS_REREAD_SECONDS`]. It sends a
/// request through the proxy that the environment or the network
/// settings of the system name, also a proxy that an auto-configuration
/// script names ([`Agents::route_for`]).
#[derive(Default)]
pub struct NativeHttpTransport {
    /// Agents of this transport alone, for a test that gives its own
    /// host. `None` shares the agents of the process.
    own: Option<Arc<Agents>>,
}

impl std::fmt::Debug for NativeHttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeHttpTransport")
            .finish_non_exhaustive()
    }
}

impl NativeHttpTransport {
    /// A transport of its own on `host`.
    #[cfg(test)]
    fn on(host: Host) -> Self {
        Self {
            own: Some(Arc::new(Agents::new(host))),
        }
    }

    fn agents(&self) -> &Agents {
        static SHARED: OnceLock<Agents> = OnceLock::new();
        match &self.own {
            Some(own) => own,
            None => SHARED.get_or_init(|| Agents::new(Host::this_device())),
        }
    }
}

/// What a transport reads from the device it runs on. A test gives its
/// own.
struct Host {
    /// The proxy that the environment names, which wins over the
    /// settings of the system.
    environment: Box<dyn Fn() -> Option<ProxyRoute> + Send + Sync>,
    system: Arc<dyn ProxySettings>,
    /// The certificate authorities that the transport trusts.
    roots: Box<dyn Fn() -> rustls::RootCertStore + Send + Sync>,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    /// How long a request waits for the answer of a script.
    script_timeout: Duration,
    /// How long a request waits for the read of a script, the lookup of
    /// its host included.
    script_read_timeout: Duration,
    /// The same for the first read of an address that automatic proxy
    /// discovery gave. No request waits for a later read of it.
    discovery_wait: Duration,
}

impl Host {
    fn this_device() -> Self {
        Self {
            environment: Box::new(ProxyRoute::of_the_environment),
            system: Arc::new(vapor_platform::NativeProxySettings::for_current_host()),
            roots: Box::new(trusted_roots),
            now: Box::new(Instant::now),
            script_timeout: Duration::from_secs(
                constants::provider::HTTP_PROXY_SCRIPT_TIMEOUT_SECONDS,
            ),
            script_read_timeout: Duration::from_secs(
                constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS,
            ),
            discovery_wait: Duration::from_secs(
                constants::provider::HTTP_PROXY_DISCOVERY_WAIT_SECONDS,
            ),
        }
    }

    /// The proxy setting of now: the environment, else the system.
    fn setting(&self) -> Setting {
        if let Some(route) = (self.environment)() {
            return Setting::Fixed(route);
        }
        match self.system.https_proxy() {
            HttpsProxy::None => Setting::Direct,
            HttpsProxy::Fixed(proxy) => Setting::Fixed(ProxyRoute::new(
                &format!("{}:{}", proxy.host, proxy.port),
                proxy.bypass,
            )),
            HttpsProxy::Script(script) => Setting::Script(script),
        }
    }
}

/// Where the proxy of a request comes from.
#[derive(Clone, PartialEq, Eq)]
enum Setting {
    Direct,
    Fixed(ProxyRoute),
    Script(ProxyScript),
}

/// The proxy that requests go through, and the hosts that go around it.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyRoute {
    /// `http://host:port`, with a user and a password when the setting
    /// has them. Never logged as it is.
    url: String,
    bypass: Vec<String>,
}

/// The address can hold a password, so the debug form has none.
impl std::fmt::Debug for ProxyRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyRoute")
            .field("url", &self.shown())
            .field("bypass", &self.bypass)
            .finish()
    }
}

impl ProxyRoute {
    /// The route the environment names: `HTTPS_PROXY`, then `ALL_PROXY`
    /// (each also in lower case), with `NO_PROXY` for the hosts that go
    /// around. That is how a server and a container say it, and it wins
    /// over the network settings of the system.
    fn of_the_environment() -> Option<Self> {
        let variable = |names: [&str; 2]| {
            names
                .into_iter()
                .filter_map(|name| std::env::var(name).ok())
                .map(|value| value.trim().to_string())
                .find(|value| !value.is_empty())
        };
        let proxy = variable(["HTTPS_PROXY", "https_proxy"])
            .or_else(|| variable(["ALL_PROXY", "all_proxy"]))?;
        let bypass = variable(["NO_PROXY", "no_proxy"])
            .map(|list| Self::rules_of_no_proxy(&list))
            .unwrap_or_default();
        Some(Self::new(&proxy, bypass))
    }

    /// `address` is `host:port`, with or without a scheme in front.
    fn new(address: &str, bypass: Vec<String>) -> Self {
        let url = if address.contains("://") {
            address.to_string()
        } else {
            format!("http://{address}")
        };
        Self { url, bypass }
    }

    /// The rules of a `NO_PROXY` list. A name in that variable also
    /// stands for every host under it (`example.com` covers
    /// `api.example.com`), as curl and the other tools read it.
    fn rules_of_no_proxy(list: &str) -> Vec<String> {
        list.split(',')
            .map(str::trim)
            .filter(|rule| !rule.is_empty())
            .map(|rule| {
                if rule == "*" || rule.starts_with('.') || rule.starts_with("*.") {
                    rule.to_string()
                } else {
                    format!(".{rule}")
                }
            })
            .collect()
    }

    fn applies_to(&self, host: &str) -> bool {
        !vapor_platform::proxy::bypasses(&self.bypass, host)
    }

    /// Whether the transport can use the route: a proxy that opens a
    /// tunnel on a plain HTTP request. A SOCKS proxy and a proxy that
    /// is itself reached over TLS are other protocols.
    fn opens_a_tunnel(&self) -> bool {
        self.url.starts_with("http://")
    }

    /// The address with no user and no password, for a log line.
    fn shown(&self) -> String {
        match (self.url.find("://"), self.url.rfind('@')) {
            (Some(scheme_end), Some(at)) if at > scheme_end => {
                format!("{}{}", &self.url[..scheme_end + 3], &self.url[at + 1..])
            }
            _ => self.url.clone(),
        }
    }
}

/// The agents of a transport: one that connects directly, one for each
/// proxy in use, and what decides which one a request takes.
struct Agents {
    host: Host,
    state: Mutex<State>,
    /// Wakes the requests that wait while a script is read or run.
    script_ended: Condvar,
}

struct State {
    tls: Arc<rustls::ClientConfig>,
    direct: ureq::Agent,
    /// The agent through each proxy in use, by its address. `None` is a
    /// proxy that cannot be used, which was logged one time.
    proxied: HashMap<String, Option<ureq::Agent>>,
    /// The roots are not read again before this time.
    roots_due: Instant,
    setting: Setting,
    /// The setting is read again at this time.
    setting_due: Instant,
    script: ScriptState,
    /// The hosts whose certificate has an issuer that no trusted
    /// authority names, since their last answer. The state of each is
    /// logged one time when it starts and one time when it ends.
    untrusted: HashSet<String>,
}

/// What the transport knows of the proxy auto-configuration script.
#[derive(Default)]
struct ScriptState {
    /// A request reads or runs the script now, and the others wait.
    running: bool,
    /// The requests that wait for that run.
    waiting: usize,
    /// Moves on with each setting and with each change of a discovered
    /// script, so a run that a change overtook records no answer.
    generation: u64,
    /// A read of the script is on its way, on a thread of its own. Each
    /// setting has its own mark: a read of the last one, which can hang
    /// for its whole time, does not hold up the next.
    reading: Arc<AtomicBool>,
    /// The text that was read, and when it is read again.
    text: Option<(Arc<str>, Instant)>,
    /// The route of each host, and when the script runs for it again.
    answers: HashMap<String, (Option<ProxyRoute>, Instant)>,
    /// No script is read or run before this time.
    idle_until: Option<Instant>,
    /// The prints of the texts that gave no answer in time and no
    /// answer since. The system cannot stop a script, so none of them
    /// runs again in this process.
    silent: HashSet<[u8; 32]>,
    /// The run that gave no answer in time, while its answer can still
    /// arrive.
    open: Option<OpenRun>,
    /// Requests go directly because the script failed. The state is
    /// logged one time when it starts and one time when it ends.
    failing: bool,
    discovery: Discovery,
    /// An answer named only proxies of a kind the transport cannot
    /// speak to, and that was logged.
    warned_of_kinds: bool,
}

/// What the transport knows of an address that automatic proxy
/// discovery gave. Nothing is set for a script that the user set.
#[derive(Default)]
struct Discovery {
    /// Whether the last read found a script. `None` before the first
    /// read of the setting. Each change is logged one time, and it is no
    /// warning: a network with no script is healthy.
    found: Option<bool>,
    /// The next read starts at this time, and one that is still on its
    /// way then counts as failed.
    due: Option<Instant>,
    /// The read on its way that no request waits for.
    read: Option<Receiver<ScriptText>>,
}

/// What a read of a script gives: its text, or a failure in words.
type ScriptText = Result<Arc<str>, String>;

impl Agents {
    fn new(host: Host) -> Self {
        let now = (host.now)();
        let tls = tls_config((host.roots)());
        Self {
            state: Mutex::new(State {
                direct: agent_builder(tls.clone()).build(),
                tls,
                proxied: HashMap::new(),
                roots_due: now
                    + Duration::from_secs(constants::provider::HTTP_ROOTS_REREAD_SECONDS),
                setting: Setting::Direct,
                setting_due: now,
                script: ScriptState::default(),
                untrusted: HashSet::new(),
            }),
            script_ended: Condvar::new(),
            host,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The agent for a request to `target`.
    fn agent_for(&self, target: &str) -> ureq::Agent {
        let route = self.route_for(target);
        let mut state = self.lock();
        route
            .and_then(|route| state.proxied_agent(&route))
            .unwrap_or_else(|| state.direct.clone())
    }

    /// The proxy for a request to `target`, or `None` when the request
    /// goes directly. The setting is read again each
    /// [`constants::provider::HTTP_PROXY_RECHECK_SECONDS`], so a device
    /// that joins or leaves a network with a proxy follows it.
    ///
    /// A script runs for a host at most one time in that interval, and
    /// one script runs in the process at a time: the other requests wait
    /// for its answer, with no lock held. The first request waits for
    /// the read of the script, at most
    /// [`constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS`] with the
    /// lookup of its host, and for its run, at most
    /// [`constants::provider::HTTP_PROXY_SCRIPT_TIMEOUT_SECONDS`]. A run
    /// with no answer by then stays open, and requests go directly until
    /// it answers or the pause ends. No run starts while one is open, and
    /// a run ends within
    /// [`constants::provider::HTTP_PROXY_SCRIPT_RUN_LIMIT_SECONDS`], so
    /// one run thread at most exists.
    ///
    /// For an address that automatic discovery gave, a request waits at
    /// most [`constants::provider::HTTP_PROXY_DISCOVERY_WAIT_SECONDS`]
    /// for the first read. A later read of it holds no request: requests
    /// follow the last text, or go directly, until it ends.
    fn route_for(&self, target: &str) -> Option<ProxyRoute> {
        let mut state = self.lock();
        loop {
            let now = (self.host.now)();
            if now >= state.setting_due {
                state.setting_due =
                    now + Duration::from_secs(constants::provider::HTTP_PROXY_RECHECK_SECONDS);
                let setting = self.host.setting();
                if setting != state.setting {
                    state.change_to(setting);
                }
            }
            state.script.settle_open(now);
            let source = match &state.setting {
                Setting::Direct => return None,
                Setting::Fixed(route) => return route.applies_to(target).then(|| route.clone()),
                Setting::Script(script) => {
                    if vapor_platform::proxy::bypasses(&script.bypass, target) {
                        return None;
                    }
                    script.source.clone()
                }
            };
            if !state.script.running {
                state.script.settle_read(&source, now);
            }
            if let Some((route, until)) = state.script.answers.get(target)
                && now < *until
            {
                return route.clone();
            }
            if state.script.running {
                state.script.waiting += 1;
                state = self
                    .script_ended
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.script.waiting -= 1;
                continue;
            }
            if state.script.open.is_some()
                || state.script.idle_until.is_some_and(|until| now < until)
            {
                // The failure that began the pause can be one of a
                // script that another setting has replaced. A discovered
                // address with no script known at it has none to run.
                let a_script_waits =
                    !source.is_discovered() || state.script.discovery.found == Some(true);
                if a_script_waits && !state.script.failing {
                    state.script.fail(
                        "No proxy auto-configuration script runs yet, after one that gave no answer; requests go directly",
                        &[],
                    );
                }
                return None;
            }
            let text = if state.script.discovery.found.is_some() {
                // The last text serves until the read ends. With none, the
                // request goes directly.
                self.read_again(&mut state, &source, now);
                let (text, _) = state.script.text.clone()?;
                Some(text)
            } else {
                let text = state.script.text.clone();
                text.filter(|(_, until)| now < *until).map(|(text, _)| text)
            };
            state.script.running = true;
            let run = ScriptRun {
                generation: state.script.generation,
                text,
                direct: state.direct.clone(),
                reading: state.script.reading.clone(),
                silent: state.script.silent.clone(),
            };
            drop(state);
            return self.run_script(run, &source, target);
        }
    }

    /// Reads the script when its text is not fresh, and runs it for
    /// `target`, with no lock held. Then it records the answer and wakes
    /// the requests that wait for it.
    fn run_script(
        &self,
        run: ScriptRun,
        source: &ScriptSource,
        target: &str,
    ) -> Option<ProxyRoute> {
        let mut running = Running {
            agents: self,
            ended: false,
        };
        let outcome = match run.text {
            Some(text) => Ok((text, false)),
            None => self.read_in_time(&run, source).map(|text| (text, true)),
        }
        .map(|(text, read)| {
            let print: [u8; 32] = Sha256::digest(text.as_bytes()).into();
            let ran = if run.silent.contains(&print) {
                Ran::Skipped
            } else {
                let answers = self.host.system.run_script(&text, target);
                match answers.recv_timeout(self.host.script_timeout) {
                    Ok(answer) => Ran::Answered(answer),
                    Err(RecvTimeoutError::Timeout) => Ran::Open(answers),
                    Err(RecvTimeoutError::Disconnected) => Ran::Answered(ScriptAnswer::Failed(
                        "the run ended with no answer".to_string(),
                    )),
                }
            };
            (text, read, print, ran)
        });
        let now = (self.host.now)();
        let mut state = self.lock();
        state.script.running = false;
        running.ended = true;
        self.script_ended.notify_all();
        let waited = state.script.waiting;
        let current = state.script.generation == run.generation;
        let recheck = now + Duration::from_secs(constants::provider::HTTP_PROXY_RECHECK_SECONDS);
        let script = &mut state.script;
        match outcome {
            Err(Unread { reason, late }) => {
                if current && source.is_discovered() {
                    script.discovery.due = Some(recheck);
                    script.discovery.read = late;
                    script.nothing_discovered(source, reason);
                } else if current {
                    script.text = None;
                    script.idle_until = Some(recheck);
                    script.fail(
                        "The proxy auto-configuration script cannot be read; requests go directly",
                        &[("error", reason)],
                    );
                }
                None
            }
            Ok((text, read, print, ran)) => {
                if current && read {
                    script.text = Some((text, recheck));
                    if source.is_discovered() {
                        script.discovery.due = Some(recheck);
                        script.discovers(source);
                    }
                }
                match ran {
                    Ran::Skipped => {
                        if current {
                            script.idle_until = Some(recheck);
                            script.fail(
                                "The proxy auto-configuration script gave no answer before, and it does not run again; requests go directly",
                                &[],
                            );
                        }
                        None
                    }
                    Ran::Open(answers) => {
                        // The pause and the mark hold whatever the
                        // setting is now: the script still runs in the
                        // system.
                        let pause = now
                            + Duration::from_secs(
                                constants::provider::HTTP_PROXY_SCRIPT_PAUSE_SECONDS,
                            );
                        script.silent.insert(print);
                        script.idle_until = Some(pause);
                        script.open = Some(OpenRun {
                            answers,
                            print,
                            host: target.to_string(),
                            generation: run.generation,
                            until: pause,
                        });
                        if current {
                            script.fail(
                                "The proxy auto-configuration script gave no answer in time; requests go directly, and no script runs for an hour",
                                &[("seconds", self.host.script_timeout.as_secs().to_string())],
                            );
                        }
                        None
                    }
                    Ran::Answered(ScriptAnswer::Failed(reason)) => {
                        if current {
                            script.answers.insert(target.to_string(), (None, recheck));
                            script.fail(
                                "The proxy auto-configuration script failed; requests go directly",
                                &[("error", reason)],
                            );
                        }
                        None
                    }
                    Ran::Answered(ScriptAnswer::Routes(routes)) => {
                        let route = first_usable(&routes);
                        if current {
                            script.record(target, &routes, recheck);
                        }
                        logging::debug(
                            "The proxy auto-configuration script answered",
                            &[
                                (
                                    "proxy",
                                    route.as_ref().map_or("none".to_string(), ProxyRoute::shown),
                                ),
                                ("waited", waited.to_string()),
                            ],
                        );
                        route
                    }
                }
            }
        }
    }

    /// Reads the script at an address, and waits for it at most the time
    /// that the host gives, the lookup of its host included. A read that
    /// ends later counts as one that failed, except for an address that
    /// automatic discovery gave: that read goes on, and its text is used
    /// when it arrives.
    fn read_in_time(&self, run: &ScriptRun, source: &ScriptSource) -> Result<Arc<str>, Unread> {
        let limit = match source {
            ScriptSource::Text(text) => return Ok(text.as_str().into()),
            ScriptSource::Url(_) => self.host.script_read_timeout,
            ScriptSource::Discovered(_) => self.host.discovery_wait,
        };
        let unread = |reason| Unread { reason, late: None };
        let read = start_read(&run.direct, source, &run.reading).map_err(unread)?;
        match read.recv_timeout(limit) {
            Ok(text) => text.map_err(unread),
            Err(_) => Err(Unread {
                reason: format!("the script was not read within {} s", limit.as_secs()),
                late: source.is_discovered().then_some(read),
            }),
        }
    }

    /// Starts the next read of the address that automatic discovery gave,
    /// when it is due. No request waits for it.
    fn read_again(&self, state: &mut State, source: &ScriptSource, now: Instant) {
        let discovery = &mut state.script.discovery;
        if discovery.read.is_some() || discovery.due.is_some_and(|due| now < due) {
            return;
        }
        match start_read(&state.direct, source, &state.script.reading) {
            Ok(read) => {
                discovery.due = Some(
                    now + Duration::from_secs(constants::provider::HTTP_PROXY_RECHECK_SECONDS),
                );
                discovery.read = Some(read);
            }
            Err(reason) => state.script.nothing_discovered(source, reason),
        }
    }

    /// After a certificate of an unknown issuer: reads the authorities
    /// again, at most once each
    /// [`constants::provider::HTTP_ROOTS_REREAD_SECONDS`], with no lock
    /// held while it reads. An authority that an administrator added
    /// while the daemon runs is then trusted with no restart.
    fn read_roots_again(&self) {
        {
            let mut state = self.lock();
            let now = (self.host.now)();
            if now < state.roots_due {
                return;
            }
            state.roots_due =
                now + Duration::from_secs(constants::provider::HTTP_ROOTS_REREAD_SECONDS);
        }
        let tls = tls_config((self.host.roots)());
        self.lock().use_tls(tls);
        logging::debug(
            "Read the certificate authorities again after a certificate of an unknown issuer",
            &[],
        );
    }

    /// A request to `host` failed on a certificate of an unknown issuer.
    /// The first one since the last answer of the host is one warning,
    /// because only someone who trusts the authority ends it; the retries
    /// after it log nothing. The authorities are read again.
    fn refused_by_issuer(&self, host: &str) {
        if self.lock().untrusted.insert(host.to_string()) {
            logging::warning(
                "Requests to a server fail: its certificate has an issuer that this device does not trust. They get through when the device trusts that authority; Vapor reads the trusted authorities again by itself",
                &[("host", host.to_string())],
            );
        }
        self.read_roots_again();
    }

    /// A request to `host` got an answer, so its certificate is trusted.
    fn answered_by(&self, host: &str) {
        if self.lock().untrusted.remove(host) {
            logging::info(
                "Requests to a server whose certificate was not trusted get through again",
                &[("host", host.to_string())],
            );
        }
    }
}

/// A script with no text, and why.
struct Unread {
    reason: String,
    /// The read, when its text is used later.
    late: Option<Receiver<ScriptText>>,
}

/// What came of a run of the script.
enum Ran {
    /// The text gave no answer before, so it did not run.
    Skipped,
    Answered(ScriptAnswer),
    /// No answer in time. The answer can still arrive here.
    Open(Receiver<ScriptAnswer>),
}

/// A run that gave no answer in time.
struct OpenRun {
    answers: Receiver<ScriptAnswer>,
    /// The print of its text.
    print: [u8; 32],
    host: String,
    generation: u64,
    /// The transport stops waiting at the end of the pause.
    until: Instant,
}

/// What a request that runs the script takes from the state.
struct ScriptRun {
    generation: u64,
    /// The text, when it was read in the last interval.
    text: Option<Arc<str>>,
    direct: ureq::Agent,
    reading: Arc<AtomicBool>,
    silent: HashSet<[u8; 32]>,
}

/// Ends a run that did not record its answer, so a panic in it leaves
/// no request waiting for ever.
struct Running<'a> {
    agents: &'a Agents,
    ended: bool,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.agents.lock().script.running = false;
            self.agents.script_ended.notify_all();
        }
    }
}

impl State {
    fn change_to(&mut self, setting: Setting) {
        self.proxied.clear();
        let script = &mut self.script;
        script.forget_answers();
        script.text = None;
        script.reading = Arc::default();
        script.warned_of_kinds = false;
        let found = std::mem::take(&mut script.discovery).found;
        match &setting {
            Setting::Direct => {
                script.failing = false;
                // No request followed a discovered address that gave no
                // script.
                let followed = match &self.setting {
                    Setting::Script(last) if last.source.is_discovered() => found == Some(true),
                    _ => true,
                };
                if followed {
                    logging::info("Requests no longer go through a proxy", &[]);
                }
            }
            Setting::Fixed(route) => {
                script.failing = false;
                let _ = self.proxied_agent(route);
            }
            // The first read tells whether the network has a script.
            Setting::Script(script_setting) if script_setting.source.is_discovered() => {}
            Setting::Script(script_setting) => {
                logging::info(
                    "Requests follow a proxy auto-configuration script",
                    &[("script", shown_source(&script_setting.source))],
                );
            }
        }
        self.setting = setting;
    }

    /// The agent through `route`, built and logged the first time.
    fn proxied_agent(&mut self, route: &ProxyRoute) -> Option<ureq::Agent> {
        if let Some(agent) = self.proxied.get(&route.url) {
            return agent.clone();
        }
        let agent = if !route.opens_a_tunnel() {
            // Before Vapor read the setting at all, such a host
            // connected directly. An agent for a kind of proxy it
            // cannot speak to would fail every request.
            logging::warning(
                "This kind of proxy is not supported; requests go directly",
                &[("proxy", route.shown())],
            );
            None
        } else {
            match proxy_agent(&self.tls, &route.url) {
                Ok(agent) => {
                    logging::info("Requests go through a proxy", &[("proxy", route.shown())]);
                    Some(agent)
                }
                Err(error) => {
                    logging::warning(
                        "The proxy setting cannot be used; requests go directly",
                        &[("proxy", route.shown()), ("error", error)],
                    );
                    None
                }
            }
        };
        self.proxied.insert(route.url.clone(), agent.clone());
        agent
    }

    /// Builds every agent again on `tls`.
    fn use_tls(&mut self, tls: Arc<rustls::ClientConfig>) {
        self.direct = agent_builder(tls.clone()).build();
        for (url, agent) in &mut self.proxied {
            if agent.is_some() {
                *agent = proxy_agent(&tls, url).ok();
            }
        }
        self.tls = tls;
    }
}

impl ScriptState {
    fn fail(&mut self, message: &str, metadata: &[(&str, String)]) {
        if self.failing {
            logging::debug(message, metadata);
        } else {
            self.failing = true;
            logging::warning(message, metadata);
        }
    }

    /// Ends the answers of a script that another one replaces, also the
    /// one of a run that is still open.
    fn forget_answers(&mut self) {
        self.answers.clear();
        self.generation += 1;
    }

    /// Takes the text of the read that no request waits for, when it has
    /// arrived. Another text ends the answers of the last one.
    fn settle_read(&mut self, source: &ScriptSource, now: Instant) {
        let Some(read) = &self.discovery.read else {
            return;
        };
        let text = match read.try_recv() {
            Ok(text) => text,
            Err(TryRecvError::Empty) if self.discovery.due.is_some_and(|due| now < due) => return,
            Err(TryRecvError::Empty) => Err("the script was not read in time".to_string()),
            Err(TryRecvError::Disconnected) => Err("the read ended with no answer".to_string()),
        };
        self.discovery.read = None;
        match text {
            Ok(text) => {
                if self.text.as_ref().is_none_or(|(last, _)| *last != text) {
                    self.forget_answers();
                }
                self.text = Some((text, self.discovery.due.unwrap_or(now)));
                self.discovers(source);
            }
            Err(reason) => self.nothing_discovered(source, reason),
        }
    }

    /// The address that automatic discovery gave has no script that can
    /// be read. That ends the answers and the failure of a script that
    /// was there before.
    fn nothing_discovered(&mut self, source: &ScriptSource, reason: String) {
        if self.text.take().is_some() {
            self.forget_answers();
        }
        self.failing = false;
        let message = "Automatic proxy discovery finds no script; requests go directly";
        let metadata = [("script", shown_source(source)), ("error", reason)];
        if self.discovery.found.replace(false) == Some(false) {
            logging::debug(message, &metadata);
        } else {
            logging::info(message, &metadata);
        }
    }

    /// The script that automatic discovery names was read.
    fn discovers(&mut self, source: &ScriptSource) {
        if self.discovery.found.replace(true) != Some(true) {
            logging::info(
                "Requests follow the proxy auto-configuration script that automatic proxy discovery found",
                &[("script", shown_source(source))],
            );
        }
    }

    fn answered(&mut self) {
        if self.failing {
            self.failing = false;
            logging::info(
                "The proxy auto-configuration script answers again; requests follow it",
                &[],
            );
        }
    }

    /// Keeps the answer of the script for `host` until `until`.
    fn record(&mut self, host: &str, routes: &[ScriptRoute], until: Instant) {
        self.answers
            .insert(host.to_string(), (first_usable(routes), until));
        self.answered();
        let names_only_other_kinds = !routes.is_empty()
            && routes
                .iter()
                .all(|route| matches!(route, ScriptRoute::Other(_)));
        if names_only_other_kinds && !self.warned_of_kinds {
            self.warned_of_kinds = true;
            logging::warning(
                "The proxy auto-configuration script names only kinds of proxy that are not supported; requests go directly",
                &[],
            );
        }
    }

    /// Takes the answer of the run that gave none in time, when it has
    /// arrived. Routes end the pause and the mark of its text, so a
    /// script that was only slow works again with no restart. A failure
    /// keeps both: the system ends a script that runs too long with a
    /// failure. At the end of the pause the transport stops waiting.
    fn settle_open(&mut self, now: Instant) {
        let Some(open) = &self.open else {
            return;
        };
        let answer = match open.answers.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) if now < open.until => return,
            Err(TryRecvError::Empty) => {
                self.open = None;
                logging::debug(
                    "No longer waiting for the proxy auto-configuration script that gave no answer",
                    &[],
                );
                return;
            }
            Err(TryRecvError::Disconnected) => {
                ScriptAnswer::Failed("the run ended with no answer".to_string())
            }
        };
        let Some(open) = self.open.take() else {
            return;
        };
        match answer {
            ScriptAnswer::Routes(routes) => {
                self.silent.remove(&open.print);
                self.idle_until = None;
                logging::debug(
                    "The proxy auto-configuration script answered late; scripts run again",
                    &[],
                );
                if open.generation == self.generation {
                    let recheck =
                        now + Duration::from_secs(constants::provider::HTTP_PROXY_RECHECK_SECONDS);
                    self.record(&open.host, &routes, recheck);
                }
            }
            ScriptAnswer::Failed(reason) => logging::debug(
                "The proxy auto-configuration script that gave no answer in time failed",
                &[("error", reason)],
            ),
        }
    }
}

/// The first route of a script that the transport can take: directly,
/// or through a proxy that opens a tunnel. A kind it cannot speak to is
/// passed over, as a client passes over a proxy that fails.
fn first_usable(routes: &[ScriptRoute]) -> Option<ProxyRoute> {
    routes.iter().find_map(|route| match route {
        ScriptRoute::Direct => Some(None),
        ScriptRoute::Proxy { host, port } => {
            Some(Some(ProxyRoute::new(&format!("{host}:{port}"), Vec::new())))
        }
        ScriptRoute::Other(_) => None,
    })?
}

/// The source of a script for a log line: the scheme and the host of
/// its address, never its path, or that the settings hold its text.
fn shown_source(source: &ScriptSource) -> String {
    match source {
        ScriptSource::Url(url) | ScriptSource::Discovered(url) => match url.split_once("://") {
            Some((scheme, _)) => format!("{scheme}://{}", host_of(url)),
            None => "an address that is not valid".to_string(),
        },
        ScriptSource::Text(_) => "the text in the settings".to_string(),
    }
}

/// Reads the script at an address on a thread of its own, which marks
/// `reading` until it ends. No read starts while the last one of the
/// setting is still on its way, so a setting has one read thread at most.
fn start_read(
    direct: &ureq::Agent,
    source: &ScriptSource,
    reading: &Arc<AtomicBool>,
) -> Result<Receiver<ScriptText>, String> {
    if reading.swap(true, Ordering::SeqCst) {
        return Err("the last read of the script has not ended".to_string());
    }
    let (read, text) = mpsc::channel();
    let started = std::thread::Builder::new()
        .name("vapor-proxy-script-read".to_string())
        .spawn({
            let (direct, source, reading) = (direct.clone(), source.clone(), reading.clone());
            move || {
                let result = read_script(&direct, &source);
                reading.store(false, Ordering::SeqCst);
                let _ = read.send(result);
            }
        });
    if let Err(error) = started {
        reading.store(false, Ordering::SeqCst);
        return Err(format!("no thread for the read: {error}"));
    }
    Ok(text)
}

/// The text of the script that `source` names. An address is read
/// directly, never through a proxy, with the cap of
/// [`constants::provider::HTTP_PROXY_SCRIPT_MAX_BYTES`]; over HTTP it
/// gets [`constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS`] in all.
fn read_script(direct: &ureq::Agent, source: &ScriptSource) -> ScriptText {
    let url = match source {
        ScriptSource::Text(text) => return Ok(text.as_str().into()),
        ScriptSource::Url(url) | ScriptSource::Discovered(url) => url.trim(),
    };
    let scheme = url
        .split_once("://")
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let bytes = match scheme.as_deref() {
        Some("http" | "https") => {
            let response = direct
                .get(url)
                .timeout(Duration::from_secs(
                    constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS,
                ))
                .call()
                .map_err(|error| in_words(&error))?;
            read_capped(response.into_reader())?
        }
        Some("file") => {
            let path = path_of_file_url(url).ok_or("the address names no file of this device")?;
            read_capped(std::fs::File::open(path).map_err(|error| io_in_words(&error))?)?
        }
        _ => return Err("a script at an address of this kind is not read".to_string()),
    };
    let text = String::from_utf8_lossy(&bytes);
    // Some networks answer every name with a page of their own, also the
    // name that automatic discovery looks for. Every script defines this
    // function.
    if source.is_discovered() && !text.contains("FindProxyForURL") {
        return Err("the address gives a page that is no script".to_string());
    }
    Ok(text.into())
}

/// The bytes of `reader`, or an error past the cap of a script.
fn read_capped(reader: impl std::io::Read) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let cap = constants::provider::HTTP_PROXY_SCRIPT_MAX_BYTES;
    let mut bytes = Vec::new();
    reader
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_in_words(&error))?;
    if bytes.len() as u64 > cap {
        return Err(format!("the script is longer than {cap} bytes"));
    }
    Ok(bytes)
}

/// The path of a `file:` address of this device, with its escapes
/// decoded: `file:///path` or `file://localhost/path`.
fn path_of_file_url(url: &str) -> Option<std::path::PathBuf> {
    let (_, rest) = url.split_once("://")?;
    let path = rest
        .strip_prefix("localhost")
        .unwrap_or(rest)
        .split(['?', '#'])
        .next()?;
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    Some(std::path::PathBuf::from(String::from_utf8(decoded).ok()?))
}

/// An agent with explicit socket and connect timeouts, and the roots
/// of `tls`. ureq's default agent leaves read and write timeouts unset
/// ("may block forever on reads"), which on the synchronous provider
/// stack would hold a worker on a stalled connection.
fn agent_builder(tls: Arc<rustls::ClientConfig>) -> ureq::AgentBuilder {
    ureq::AgentBuilder::new()
        .tls_config(tls)
        .timeout_connect(Duration::from_secs(
            constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS,
        ))
        .timeout_read(Duration::from_secs(
            constants::provider::HTTP_SOCKET_TIMEOUT_SECONDS,
        ))
        .timeout_write(Duration::from_secs(
            constants::provider::HTTP_SOCKET_TIMEOUT_SECONDS,
        ))
}

/// An agent that sends each request through the proxy at `url`, or
/// why it cannot, in words.
fn proxy_agent(tls: &Arc<rustls::ClientConfig>, url: &str) -> Result<ureq::Agent, String> {
    let proxy = ureq::Proxy::new(url).map_err(|error| in_words(&error))?;
    Ok(agent_builder(tls.clone()).proxy(proxy).build())
}

/// TLS for every agent: the certificate authorities that ship with
/// Vapor, and the ones the system trusts. A network that inspects TLS
/// signs each site with an authority of its own, which the
/// administrator of the device put in the trust store of the system;
/// with the shipped list alone every request there fails. The shipped
/// list stays, so a trust store that cannot be read costs nothing.
fn tls_config(roots: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
    // The provider is named, as `ureq` names it: with no process-wide
    // default set, the plain builder would panic.
    let config = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::ring::default_provider().into(),
    )
    .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
    .expect("the ring provider has suites for TLS 1.2 and 1.3")
    .with_root_certificates(roots)
    .with_no_client_auth();
    Arc::new(config)
}

/// The shipped authorities, and with them the ones the system trusts.
fn trusted_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let shipped = roots.len();
    let system = rustls_native_certs::load_native_certs();
    let (added, unusable) = roots.add_parsable_certificates(system.certs);
    logging::debug(
        "Loaded the certificate authorities of the HTTP transport",
        &[
            ("shipped", shipped.to_string()),
            ("from_the_system", added.to_string()),
            ("unusable", unusable.to_string()),
            ("read_errors", system.errors.len().to_string()),
        ],
    );
    roots
}

/// A failure of `ureq` in words: its kind and the error under it, where
/// Vapor has words for that one. No text of a library is in them. The
/// one of `ureq` can hold the address of the request or of a redirect,
/// and a header that it refused, with the sign-in in it. The one of
/// `rustls` can hold the names that the server put into its
/// certificate. Each would reach the error of an intent, the log, and
/// the status of a profile.
fn in_words(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Status(status, _) => format!("HTTP status {status}"),
        ureq::Error::Transport(transport) => {
            let mut words = transport.kind().to_string();
            if let Some(cause) = std::error::Error::source(transport).and_then(cause_in_words) {
                words.push_str(": ");
                words.push_str(&cause);
            }
            words
        }
    }
}

/// The error under a failure of `ureq`: one of input or output, or of
/// TLS. Any other one adds nothing that the kind does not say.
fn cause_in_words(source: &(dyn std::error::Error + 'static)) -> Option<String> {
    if let Some(io) = source.downcast_ref::<std::io::Error>() {
        return Some(io_in_words(io));
    }
    source
        .downcast_ref::<rustls::Error>()
        .map(|tls| tls_in_words(tls).to_string())
}

/// An error of input or output that came from `ureq`: the words of its
/// code of the system, the ones of [`tls_in_words`], or only its kind. `ureq`
/// writes the bytes of an answer into the text of some of them, such as
/// a line of a header that did not end.
fn io_in_words(io: &std::io::Error) -> String {
    if let Some(code) = io.raw_os_error() {
        return std::io::Error::from_raw_os_error(code).to_string();
    }
    match io
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(tls) => tls_in_words(tls).to_string(),
        None => io.kind().to_string(),
    }
}

/// What went wrong with TLS, by its kind.
fn tls_in_words(error: &rustls::Error) -> &'static str {
    use rustls::CertificateError as Certificate;
    match error {
        rustls::Error::InvalidCertificate(certificate) => match certificate {
            Certificate::NotValidForName | Certificate::NotValidForNameContext { .. } => {
                "the certificate of the server is for another name"
            }
            Certificate::Expired | Certificate::ExpiredContext { .. } => {
                "the certificate of the server has expired, or the clock of this device is wrong"
            }
            Certificate::NotValidYet | Certificate::NotValidYetContext { .. } => {
                "the certificate of the server is not valid yet, or the clock of this device is wrong"
            }
            Certificate::UnknownIssuer => {
                "this device does not trust the issuer of the certificate of the server"
            }
            Certificate::Revoked => "the certificate of the server was revoked",
            Certificate::UnsupportedSignatureAlgorithmContext { .. }
            | Certificate::UnsupportedSignatureAlgorithmForPublicKeyContext { .. } => {
                "the certificate of the server has a signature that Vapor cannot check"
            }
            _ => "the certificate of the server is not valid",
        },
        rustls::Error::NoCertificatesPresented => "the server sent no certificate",
        rustls::Error::PeerIncompatible(_) => {
            "the server offers no version of TLS or no cipher that Vapor uses"
        }
        rustls::Error::AlertReceived(_) => "the server refused the TLS connection",
        _ => "the TLS connection failed",
    }
}

/// Whether a request that failed with `kind` stays failed until
/// someone acts: none of these is a network that comes back.
fn lasts(kind: ureq::ErrorKind) -> bool {
    matches!(
        kind,
        ureq::ErrorKind::ProxyUnauthorized
            | ureq::ErrorKind::BadHeader
            | ureq::ErrorKind::InvalidUrl
            | ureq::ErrorKind::UnknownScheme
            | ureq::ErrorKind::InvalidProxyUrl
    )
}

/// Whether a request failed on a certificate whose issuer no trusted
/// authority names.
fn of_an_unknown_issuer(error: &ureq::Error) -> bool {
    let ureq::Error::Transport(transport) = error else {
        return false;
    };
    std::error::Error::source(transport)
        .and_then(|source| source.downcast_ref::<std::io::Error>())
        .and_then(|io| io.get_ref())
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|tls| {
            matches!(
                tls,
                rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
            )
        })
}

/// The host of `url`: what a bypass rule is matched on.
fn host_of(url: &str) -> &str {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    host.split(':').next().unwrap_or(host)
}

impl HttpTransport for NativeHttpTransport {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        self.send(request).map(|(response, _)| response)
    }

    fn execute_there(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let server = |url: &str| url.split('/').take(3).collect::<Vec<_>>().join("/");
        let asked = server(&request.url);
        let (response, answered) = self.send(request)?;
        if server(&answered) != asked {
            return Err(HttpTransportError::new(
                "Sent On",
                "another server answered",
            ));
        }
        Ok(response)
    }
}

impl NativeHttpTransport {
    /// The answer, and the address that it came from.
    fn send(&self, request: HttpRequest) -> Result<(HttpResponse, String), HttpTransportError> {
        let host = host_of(&request.url);
        let agent = self.agents().agent_for(host);
        let mut builder = agent.request(request.method, &request.url);
        for (name, value) in &request.headers {
            builder = builder.set(name, value);
        }
        let result = if request.body.is_empty() {
            builder.call()
        } else {
            builder.send_bytes(&request.body)
        };
        let response = match result {
            Ok(response) => response,
            // ureq returns HTTP >= 400 as Error::Status: surface those
            // as responses, not transport failures.
            Err(ureq::Error::Status(_code, response)) => response,
            Err(error) => {
                if of_an_unknown_issuer(&error) {
                    self.agents().refused_by_issuer(host);
                }
                return Err(HttpTransportError {
                    message: in_words(&error),
                    class: error.kind().to_string(),
                    lasting: lasts(error.kind()),
                });
            }
        };
        self.agents().answered_by(host);

        let answered = response.get_url().to_string();
        let status = response.status();
        let headers: Vec<(String, String)> = response
            .headers_names()
            .into_iter()
            .filter_map(|name| {
                response
                    .header(&name)
                    .map(|value| (name.clone(), value.to_string()))
            })
            .collect();
        let mut body = Vec::new();
        use std::io::Read;
        let cap = constants::provider::MAX_HTTP_RESPONSE_BYTES;
        // Read one byte past the cap so we can distinguish "exactly the
        // cap" from "over the cap" and error instead of silently truncating
        // (a truncated body would otherwise complete a download as a
        // self-consistent-but-corrupt file).
        response
            .into_reader()
            .take(cap + 1)
            .read_to_end(&mut body)
            .map_err(|error| {
                HttpTransportError::new(
                    "Answer Read Failed",
                    format!("cannot read response body: {}", io_in_words(&error)),
                )
            })?;
        if body.len() as u64 > cap {
            return Err(HttpTransportError::new(
                "Answer Too Large",
                format!("response body exceeded the {cap}-byte cap"),
            ));
        }
        let response = HttpResponse {
            status,
            headers,
            body,
        };
        Ok((response, answered))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use vapor_platform::FixedProxySettings;

    /// A test authority, and a certificate for `cloud.test` that it
    /// signed, with its key, and the same with an end in the past. They
    /// protect nothing; the README next to them says how they were made.
    const AUTHORITY: &[u8] = include_bytes!("../tests/fixtures/tls/authority.test.der");
    const CLOUD: &[u8] = include_bytes!("../tests/fixtures/tls/cloud.test.der");
    const EXPIRED: &[u8] = include_bytes!("../tests/fixtures/tls/expired.test.der");
    const CLOUD_KEY: &[u8] = include_bytes!("../tests/fixtures/tls/cloud.test.key.der");

    /// The text of a script. The fake runner does not read it; the
    /// system runs no script in these tests.
    const PROXY_SCRIPT: &str =
        "function FindProxyForURL(url, host) { return \"PROXY proxy.example:3128\"; }";

    const RECHECK: u64 = constants::provider::HTTP_PROXY_RECHECK_SECONDS;

    /// The line of a script that cannot run yet.
    const NO_SCRIPT_YET: &str = "No proxy auto-configuration script runs yet, after one that gave no answer; requests go directly. ";

    fn route(address: &str, bypass: &[&str]) -> ProxyRoute {
        ProxyRoute::new(
            address,
            bypass.iter().map(|rule| rule.to_string()).collect(),
        )
    }

    fn get(url: &str) -> HttpRequest {
        HttpRequest {
            method: "GET",
            url: url.to_string(),
            headers: Vec::new(),
            body: Arc::new(Vec::new()),
        }
    }

    /// The authorities that ship, with the test authority when the
    /// device trusts it.
    fn roots(with_the_test_authority: bool) -> rustls::RootCertStore {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if with_the_test_authority {
            roots
                .add(CertificateDer::from(AUTHORITY))
                .expect("the test authority");
        }
        roots
    }

    /// A host whose environment names `route`, whose system names no
    /// proxy, which trusts the authorities that ship, on the real time.
    fn host(route: impl Fn() -> Option<ProxyRoute> + Send + Sync + 'static) -> Host {
        Host {
            environment: Box::new(route),
            system: Arc::new(FixedProxySettings::new(HttpsProxy::None)),
            roots: Box::new(|| roots(false)),
            now: Box::new(Instant::now),
            // The fake answers before the run returns, or holds it.
            script_timeout: Duration::ZERO,
            script_read_timeout: Duration::from_secs(
                constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS,
            ),
            // The servers of these tests answer at once, also on a
            // machine under load.
            discovery_wait: Duration::from_secs(constants::provider::HTTP_CONNECT_TIMEOUT_SECONDS),
        }
    }

    /// A host whose system names `system`.
    fn host_with(system: &Arc<FixedProxySettings>, clock: &TestClock) -> Host {
        Host {
            system: system.clone(),
            now: clock.boxed(),
            ..host(|| None)
        }
    }

    fn script(source: ScriptSource, bypass: &[&str]) -> HttpsProxy {
        HttpsProxy::Script(ProxyScript {
            source,
            bypass: bypass.iter().map(|rule| rule.to_string()).collect(),
        })
    }

    fn through(host: &str, port: u16) -> ScriptAnswer {
        ScriptAnswer::Routes(vec![ScriptRoute::Proxy {
            host: host.to_string(),
            port,
        }])
    }

    /// The hosts that a runner ran a script for, in order.
    #[derive(Clone, Default)]
    struct Runs(Arc<Mutex<Vec<String>>>);

    impl Runs {
        fn record(&self, host: &str) {
            self.0.lock().expect("runs").push(host.to_string());
        }

        fn hosts(&self) -> Vec<String> {
            self.0.lock().expect("runs").clone()
        }
    }

    /// A clock that moves only when the test moves it.
    #[derive(Clone)]
    struct TestClock(Arc<Mutex<Instant>>);

    impl TestClock {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Instant::now())))
        }

        fn boxed(&self) -> Box<dyn Fn() -> Instant + Send + Sync> {
            let clock = self.0.clone();
            Box::new(move || *clock.lock().expect("clock"))
        }

        fn advance(&self, seconds: u64) {
            *self.0.lock().expect("clock") += Duration::from_secs(seconds);
        }
    }

    fn through_a_proxy(agents: &Agents, host: &str) -> bool {
        agents
            .route_for(host)
            .and_then(|route| agents.lock().proxied_agent(&route))
            .is_some()
    }

    /// A proxy of this device that answers `CONNECT` itself and ends TLS
    /// with a certificate for `cloud.test`, as a network that inspects
    /// TLS does, and answers each request with `ok`. Nothing leaves the
    /// device: a client asks the proxy for the tunnel by name, so the
    /// name `cloud.test` is never looked up.
    struct InspectingProxy {
        address: std::net::SocketAddr,
        tunnels: Arc<Mutex<Vec<String>>>,
        over: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl InspectingProxy {
        fn start() -> Self {
            Self::with_certificate(CLOUD)
        }

        fn with_certificate(certificate: &[u8]) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let address = listener.local_addr().expect("address");
            let config = Arc::new(
                rustls::ServerConfig::builder_with_provider(
                    rustls::crypto::ring::default_provider().into(),
                )
                .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
                .expect("versions")
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(certificate.to_vec())],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(CLOUD_KEY.to_vec())),
                )
                .expect("the certificate for cloud.test"),
            );
            let tunnels = Arc::new(Mutex::new(Vec::new()));
            let over = Arc::new(AtomicBool::new(false));
            let thread = {
                let tunnels = tunnels.clone();
                let over = over.clone();
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        if over.load(Ordering::SeqCst) {
                            return;
                        }
                        if let Ok(stream) = stream {
                            Self::serve(stream, config.clone(), &tunnels);
                        }
                    }
                })
            };
            Self {
                address,
                tunnels,
                over,
                thread: Some(thread),
            }
        }

        fn route(&self) -> ProxyRoute {
            route(&self.address.to_string(), &[])
        }

        /// The first line of each tunnel that a client asked for.
        fn tunnels(&self) -> Vec<String> {
            self.tunnels.lock().expect("tunnels").clone()
        }

        /// One connection: the tunnel, TLS, and one answer. A client
        /// that refuses the certificate ends it.
        fn serve(
            mut stream: TcpStream,
            config: Arc<rustls::ServerConfig>,
            tunnels: &Mutex<Vec<String>>,
        ) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            let Some(head) = head_of(&mut stream) else {
                return;
            };
            tunnels
                .lock()
                .expect("tunnels")
                .push(head.lines().next().unwrap_or_default().to_string());
            if stream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .is_err()
            {
                return;
            }
            let Ok(connection) = rustls::ServerConnection::new(config) else {
                return;
            };
            let mut tls = rustls::StreamOwned::new(connection, stream);
            if head_of(&mut tls).is_none() {
                return;
            }
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    }

    impl Drop for InspectingProxy {
        fn drop(&mut self) {
            self.over.store(true, Ordering::SeqCst);
            // A connection of its own wakes the listener to see the end.
            let _ = TcpStream::connect(self.address);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// The head of a request, read one byte at a time, so no byte after
    /// it is taken from the stream.
    fn head_of(stream: &mut impl Read) -> Option<String> {
        let mut head = Vec::new();
        let mut byte = [0_u8];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).ok()? != 1 {
                return None;
            }
            head.push(byte[0]);
        }
        Some(String::from_utf8_lossy(&head).into_owned())
    }

    /// A server of this device that gives each request the next answer
    /// of `answers`, and ends with them.
    fn serve_answers(answers: Vec<Vec<u8>>) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = listener.accept().expect("request");
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                head_of(&mut stream).expect("a request");
                stream.write_all(&answer).expect("answer");
            }
        });
        (address, server)
    }

    fn answer(status: &str, body: &[u8]) -> Vec<u8> {
        let mut answer = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        answer.extend_from_slice(body);
        answer
    }

    #[test]
    fn a_network_that_inspects_tls_is_reached_when_the_device_trusts_its_authority() {
        let proxy = InspectingProxy::start();
        let inspected = proxy.route();
        let trusting = NativeHttpTransport::on(Host {
            roots: Box::new(|| roots(true)),
            ..host(move || Some(inspected.clone()))
        });
        let answer = trusting
            .execute(get("https://cloud.test/drive/v3/about"))
            .expect("an answer through the proxy that inspects TLS");
        assert_eq!(
            (answer.status, answer.body.as_slice()),
            (200, b"ok".as_slice())
        );
        let inspected = proxy.route();
        let not_trusting = NativeHttpTransport::on(host(move || Some(inspected.clone())));
        let refused = not_trusting
            .execute(get("https://cloud.test/drive/v3/about"))
            .expect_err("an authority the device does not trust");
        assert_eq!(
            refused.message,
            "Connection Failed: this device does not trust the issuer of the certificate of the \
             server"
        );
        assert!(!refused.lasting, "an administrator can add the authority");
        assert_eq!(
            proxy.tunnels(),
            vec!["CONNECT cloud.test:443 HTTP/1.1".to_string(); 2],
            "each request asked the proxy for a tunnel to the host"
        );
    }

    /// The library names the hosts of the certificate and its two dates.
    /// A server writes them, so no message holds them.
    #[test]
    fn a_certificate_that_is_refused_is_named_by_the_kind_of_its_fault() {
        for (certificate, host_name, fault) in [
            (
                CLOUD,
                "other.test",
                "the certificate of the server is for another name",
            ),
            (
                EXPIRED,
                "cloud.test",
                "the certificate of the server has expired, or the clock of this device is wrong",
            ),
        ] {
            let proxy = InspectingProxy::with_certificate(certificate);
            let inspected = proxy.route();
            let transport = NativeHttpTransport::on(Host {
                roots: Box::new(|| roots(true)),
                ..host(move || Some(inspected.clone()))
            });
            let refused = transport
                .execute(get(&format!("https://{host_name}/drive/v3/about")))
                .expect_err("a certificate that is not valid here");
            assert_eq!(refused.message, format!("Connection Failed: {fault}"));
            assert_eq!(refused.class, "Connection Failed");
        }
        // A valid certificate whose algorithm the library does not have.
        let not_checked = rustls::CertificateError::UnsupportedSignatureAlgorithmContext {
            signature_algorithm_id: Vec::new(),
            supported_algorithms: Vec::new(),
        };
        assert_eq!(
            tls_in_words(&not_checked.into()),
            "the certificate of the server has a signature that Vapor cannot check"
        );
    }

    #[test]
    fn an_authority_added_while_the_transport_runs_is_trusted_after_an_unknown_issuer() {
        let proxy = InspectingProxy::start();
        let inspected = proxy.route();
        let clock = TestClock::new();
        let trusted = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let transport = NativeHttpTransport::on(Host {
            roots: {
                let trusted = trusted.clone();
                let reads = reads.clone();
                Box::new(move || {
                    reads.fetch_add(1, Ordering::SeqCst);
                    roots(trusted.load(Ordering::SeqCst))
                })
            },
            now: clock.boxed(),
            ..host(move || Some(inspected.clone()))
        });
        let request = || transport.execute(get("https://cloud.test/drive/v3/about"));
        // The administrator adds the authority after the transport read
        // the roots.
        trusted.store(true, Ordering::SeqCst);
        request().expect_err("the roots that the transport read when it started");
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "no read again within ten minutes of the last"
        );
        clock.advance(constants::provider::HTTP_ROOTS_REREAD_SECONDS);
        request().expect_err("the request whose failure reads the roots again");
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        let answer = request().expect("the authority is trusted now");
        assert_eq!(answer.status, 200);
        request().expect("again");
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_untrusted_issuer_is_one_warning_for_all_the_retries_until_an_answer() {
        let proxy = InspectingProxy::start();
        let inspected = proxy.route();
        let clock = TestClock::new();
        let trusted = Arc::new(AtomicBool::new(false));
        let transport = NativeHttpTransport::on(Host {
            roots: {
                let trusted = trusted.clone();
                Box::new(move || roots(trusted.load(Ordering::SeqCst)))
            },
            now: clock.boxed(),
            ..host(move || Some(inspected.clone()))
        });
        let request = || transport.execute(get("https://cloud.test/drive/v3/files/the-file-id"));
        let _ = crate::logging::seen::take_warnings();
        // Retries while the device does not trust the authority, each
        // with a read of the authorities.
        for _ in 0..4 {
            request().expect_err("an authority that the device does not trust");
            clock.advance(constants::provider::HTTP_ROOTS_REREAD_SECONDS);
        }
        assert_eq!(
            crate::logging::seen::take_warnings(),
            [
                "Requests to a server fail: its certificate has an issuer that this device does not trust. They get through when the device trusts that authority; Vapor reads the trusted authorities again by itself. host=cloud.test"
            ],
            "one warning, with the host and no part of the path"
        );
        let _ = crate::logging::seen::take();
        // An administrator adds the authority. The next failure reads it.
        trusted.store(true, Ordering::SeqCst);
        request().expect_err("the authorities that the transport read before");
        request().expect("the authority is trusted now");
        request().expect("again");
        assert_eq!(crate::logging::seen::take_warnings(), Vec::<String>::new());
        assert_eq!(
            crate::logging::seen::take(),
            [
                "Requests to a server whose certificate was not trusted get through again. host=cloud.test"
            ],
            "one line when the state ends, and none for the read of the authorities"
        );
    }

    #[test]
    fn a_request_goes_through_the_proxy_that_a_script_names() {
        let proxy = InspectingProxy::start();
        let port = proxy.address.port();
        let runs = Runs::default();
        let system = Arc::new(
            FixedProxySettings::new(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]))
                .with_runner({
                    let runs = runs.clone();
                    move |_, host| {
                        runs.record(host);
                        // A kind of proxy the transport cannot speak to
                        // is passed over for the next one.
                        Some(ScriptAnswer::Routes(vec![
                            ScriptRoute::Other("kCFProxyTypeSOCKS".to_string()),
                            ScriptRoute::Proxy {
                                host: "127.0.0.1".to_string(),
                                port,
                            },
                            ScriptRoute::Direct,
                        ]))
                    }
                }),
        );
        let transport = NativeHttpTransport::on(Host {
            roots: Box::new(|| roots(true)),
            ..host_with(&system, &TestClock::new())
        });
        for _ in 0..2 {
            let answer = transport
                .execute(get("https://cloud.test/drive/v3/about"))
                .expect("an answer through the proxy that the script names");
            assert_eq!(answer.status, 200);
        }
        assert_eq!(proxy.tunnels().len(), 2);
        assert_eq!(runs.hosts(), ["cloud.test"], "one run for the host");
    }

    #[test]
    fn a_script_runs_one_time_for_each_host_in_an_interval() {
        let clock = TestClock::new();
        let runs = Runs::default();
        let system = Arc::new(
            FixedProxySettings::new(script(
                ScriptSource::Text(PROXY_SCRIPT.to_string()),
                &["*.local"],
            ))
            .with_runner({
                let runs = runs.clone();
                move |_, host| {
                    runs.record(host);
                    Some(through("proxy.example", 3128))
                }
            }),
        );
        let agents = Agents::new(host_with(&system, &clock));
        let proxy = Some(route("proxy.example:3128", &[]));
        assert_eq!(agents.route_for("www.googleapis.com"), proxy);
        assert_eq!(agents.route_for("www.googleapis.com"), proxy);
        assert_eq!(agents.route_for("oauth2.googleapis.com"), proxy);
        assert_eq!(
            agents.route_for("nas.local"),
            None,
            "a bypass rule goes around the script"
        );
        assert_eq!(
            runs.hosts(),
            ["www.googleapis.com", "oauth2.googleapis.com"]
        );
        clock.advance(RECHECK);
        assert_eq!(agents.route_for("www.googleapis.com"), proxy);
        assert_eq!(runs.hosts().len(), 3, "the answer is kept for one interval");
    }

    #[test]
    fn a_script_with_no_answer_never_runs_again_and_no_script_runs_for_an_hour() {
        const SILENT: &str = "function FindProxyForURL(url, host) { return longWork(); }";
        let clock = TestClock::new();
        let runs = Arc::new(Mutex::new(Vec::<String>::new()));
        let system = Arc::new(
            FixedProxySettings::new(script(ScriptSource::Text(SILENT.to_string()), &[]))
                .with_runner({
                    let runs = runs.clone();
                    move |text, _| {
                        runs.lock().expect("runs").push(text.to_string());
                        // The run of the silent text never answers.
                        (text != SILENT).then(|| through("proxy.example", 3128))
                    }
                }),
        );
        let agents = Agents::new(host_with(&system, &clock));
        let failing = || agents.lock().script.failing;
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert!(failing());
        assert_eq!(agents.route_for("oauth2.googleapis.com"), None);
        // A server that gives a new text at each read starts no run in
        // the hour after a run with no answer.
        system.set(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]));
        clock.advance(RECHECK);
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(runs.lock().expect("runs").len(), 1);
        clock.advance(constants::provider::HTTP_PROXY_SCRIPT_PAUSE_SECONDS);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            Some(route("proxy.example:3128", &[]))
        );
        assert!(!failing(), "the state ends with an answer");
        // The text that gave no answer is never run again.
        system.set(script(ScriptSource::Text(SILENT.to_string()), &[]));
        clock.advance(constants::provider::HTTP_PROXY_SCRIPT_PAUSE_SECONDS);
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert!(failing());
        assert_eq!(
            *runs.lock().expect("runs"),
            [SILENT.to_string(), PROXY_SCRIPT.to_string()]
        );
    }

    /// A system whose script holds its first run open, and answers each
    /// run after it through `proxy.example`.
    fn slow_at_first(runs: &Runs) -> Arc<FixedProxySettings> {
        Arc::new(
            FixedProxySettings::new(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]))
                .with_runner({
                    let runs = runs.clone();
                    move |_, host| {
                        runs.record(host);
                        (runs.hosts().len() > 1).then(|| through("proxy.example", 3128))
                    }
                }),
        )
    }

    #[test]
    fn a_script_that_answers_late_is_followed_again_with_no_restart() {
        let clock = TestClock::new();
        let runs = Runs::default();
        let system = slow_at_first(&runs);
        let agents = Agents::new(host_with(&system, &clock));
        let failing = || agents.lock().script.failing;
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert!(failing());
        assert_eq!(agents.route_for("oauth2.googleapis.com"), None, "no run");
        system.answer_held(&through("proxy.example", 3128));
        let proxy = Some(route("proxy.example:3128", &[]));
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            proxy,
            "the late answer is used"
        );
        assert!(!failing(), "the late answer ends the state");
        assert_eq!(
            agents.route_for("oauth2.googleapis.com"),
            proxy,
            "the text runs again before the end of the hour"
        );
        assert_eq!(
            runs.hosts(),
            ["www.googleapis.com", "oauth2.googleapis.com"]
        );
    }

    #[test]
    fn a_script_that_fails_late_runs_no_more() {
        let clock = TestClock::new();
        let runs = Runs::default();
        let system = slow_at_first(&runs);
        let agents = Agents::new(host_with(&system, &clock));
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        // The system ends a script that runs too long with a failure.
        system.answer_held(&ScriptAnswer::Failed("the script ran too long".to_string()));
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        clock.advance(constants::provider::HTTP_PROXY_SCRIPT_PAUSE_SECONDS);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            None,
            "the text never runs again"
        );
        assert!(agents.lock().script.failing);
        assert_eq!(runs.hosts(), ["www.googleapis.com"]);
    }

    /// Agents whose script names `then` as the next setting while its
    /// first run goes on, as a device that joins another network does,
    /// and gives no answer. `nas.local` goes around every script.
    fn overtaken_by(then: HttpsProxy, clock: &TestClock) -> (Arc<Agents>, Arc<FixedProxySettings>) {
        let running = Arc::new(OnceLock::<(Arc<Agents>, Arc<FixedProxySettings>)>::new());
        let system = Arc::new(
            FixedProxySettings::new(script(
                ScriptSource::Text(PROXY_SCRIPT.to_string()),
                &["nas.local"],
            ))
            .with_runner({
                let (running, clock) = (running.clone(), clock.clone());
                move |_, _| {
                    let (agents, system) = running.get().expect("the agents");
                    system.set(then.clone());
                    clock.advance(RECHECK);
                    // This request reads the setting again.
                    agents.route_for("nas.local");
                    None
                }
            }),
        );
        let agents = Arc::new(Agents::new(host_with(&system, clock)));
        assert!(running.set((agents.clone(), system.clone())).is_ok());
        (agents, system)
    }

    #[test]
    fn a_run_that_a_fixed_proxy_overtook_starts_no_failure() {
        let clock = TestClock::new();
        let (agents, system) = overtaken_by(
            HttpsProxy::Fixed(vapor_platform::SystemProxy {
                host: "proxy.example".to_string(),
                port: 3128,
                bypass: Vec::new(),
            }),
            &clock,
        );
        let _ = crate::logging::seen::take_warnings();
        agents.route_for("www.googleapis.com");
        assert!(!agents.lock().script.failing);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            Some(route("proxy.example:3128", &[]))
        );
        assert_eq!(crate::logging::seen::take_warnings(), Vec::<String>::new());
        // The script still runs in the system, so the pause holds when
        // the device comes back to the network of the script.
        system.set(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]));
        clock.advance(RECHECK);
        for _ in 0..2 {
            assert_eq!(agents.route_for("www.googleapis.com"), None);
        }
        assert_eq!(crate::logging::seen::take_warnings(), [NO_SCRIPT_YET]);
    }

    #[test]
    fn a_script_that_waits_for_the_run_of_another_one_is_one_warning() {
        let clock = TestClock::new();
        let (agents, _) = overtaken_by(
            script(
                ScriptSource::Text(PROXY_SCRIPT.replace("3128", "8080")),
                &["nas.local"],
            ),
            &clock,
        );
        let _ = crate::logging::seen::take_warnings();
        agents.route_for("www.googleapis.com");
        for _ in 0..2 {
            assert_eq!(agents.route_for("www.googleapis.com"), None);
        }
        assert_eq!(crate::logging::seen::take_warnings(), [NO_SCRIPT_YET]);
    }

    #[test]
    fn only_an_answer_with_no_route_to_take_warns_of_the_kinds_of_proxy() {
        let socks = || ScriptRoute::Other("kCFProxyTypeSOCKS".to_string());
        let proxy = || ScriptRoute::Proxy {
            host: "proxy.example".to_string(),
            port: 3128,
        };
        for (routes, warnings) in [
            (vec![socks(), ScriptRoute::Direct], 0),
            (vec![ScriptRoute::Direct, socks()], 0),
            (vec![socks(), proxy()], 0),
            (vec![socks()], 1),
        ] {
            let system = Arc::new(
                FixedProxySettings::new(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]))
                    .with_runner({
                        let answer = ScriptAnswer::Routes(routes.clone());
                        move |_, _| Some(answer.clone())
                    }),
            );
            let agents = Agents::new(host_with(&system, &TestClock::new()));
            let _ = crate::logging::seen::take_warnings();
            agents.route_for("www.googleapis.com");
            agents.route_for("oauth2.googleapis.com");
            assert_eq!(
                crate::logging::seen::take_warnings().len(),
                warnings,
                "{routes:?}"
            );
        }
    }

    #[test]
    fn a_script_that_cannot_be_read_gives_direct_requests_until_the_recheck() {
        let cap = constants::provider::HTTP_PROXY_SCRIPT_MAX_BYTES as usize;
        let (address, server) = serve_answers(vec![
            answer("404 Not Found", b""),
            answer("200 OK", PROXY_SCRIPT.as_bytes()),
            answer("200 OK", &vec![b' '; cap + 1]),
        ]);
        let clock = TestClock::new();
        let runs = Arc::new(Mutex::new(Vec::<String>::new()));
        let system = Arc::new(
            FixedProxySettings::new(script(
                ScriptSource::Url(format!("http://{address}/proxy.pac")),
                &[],
            ))
            .with_runner({
                let runs = runs.clone();
                move |text, _| {
                    runs.lock().expect("runs").push(text.to_string());
                    Some(through("proxy.example", 3128))
                }
            }),
        );
        let agents = Agents::new(host_with(&system, &clock));
        let failing = || agents.lock().script.failing;
        assert_eq!(agents.route_for("www.googleapis.com"), None, "a 404");
        assert!(failing());
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            None,
            "no read again before the recheck"
        );
        clock.advance(RECHECK);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            Some(route("proxy.example:3128", &[]))
        );
        assert!(!failing());
        clock.advance(RECHECK);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            None,
            "a script over the cap"
        );
        assert!(failing());
        server.join().expect("server");
        system.set(script(
            ScriptSource::Url("ftp://wpad.example/proxy.pac".to_string()),
            &[],
        ));
        clock.advance(RECHECK);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            None,
            "an address of another kind"
        );
        assert_eq!(*runs.lock().expect("runs"), [PROXY_SCRIPT.to_string()]);
    }

    /// The lines of a discovered address, without their fields.
    const NOTHING_DISCOVERED: &str =
        "Automatic proxy discovery finds no script; requests go directly";
    const DISCOVERED: &str =
        "Requests follow the proxy auto-configuration script that automatic proxy discovery found";

    /// The INFO lines since the last take of them, without their fields.
    fn told() -> Vec<String> {
        crate::logging::seen::take()
            .iter()
            .map(|line| line.split(". ").next().unwrap_or(line).to_string())
            .collect()
    }

    fn warned() -> Vec<String> {
        crate::logging::seen::take_warnings()
    }

    /// Agents on a device whose network settings name a script at
    /// `source`, which answers through `proxy.example`.
    fn following(source: ScriptSource, clock: &TestClock) -> (Agents, Arc<FixedProxySettings>) {
        let system = Arc::new(
            FixedProxySettings::new(script(source, &[]))
                .with_runner(|_, _| Some(through("proxy.example", 3128))),
        );
        (Agents::new(host_with(&system, clock)), system)
    }

    fn discovered_at(address: std::net::SocketAddr) -> ScriptSource {
        ScriptSource::Discovered(format!("http://{address}/wpad.dat"))
    }

    /// Waits for the read that no request waits for, and has the
    /// transport take what it gave.
    fn settle(agents: &Agents) {
        while agents.lock().script.discovery.read.is_some() {
            agents.route_for("nas.local");
            std::thread::yield_now();
        }
    }

    /// A server that takes a connection and answers `with` when the test
    /// says so on the sender. The receiver tells of the connection.
    fn serve_when_told(
        with: Vec<u8>,
    ) -> (
        std::net::SocketAddr,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let (reached, connection) = std::sync::mpsc::channel();
        let (go, told_to_go) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            reached.send(()).expect("reached");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            head_of(&mut stream).expect("a request");
            if told_to_go.recv().is_ok() {
                stream.write_all(&with).expect("answer");
            }
        });
        (address, connection, go, server)
    }

    #[test]
    fn a_network_where_discovery_finds_no_script_is_no_warning() {
        let missing = || answer("404 Not Found", b"");
        let (address, server) = serve_answers(vec![missing(), missing(), missing()]);
        let clock = TestClock::new();
        let (agents, system) = following(discovered_at(address), &clock);
        for _ in 0..3 {
            assert_eq!(agents.route_for("www.googleapis.com"), None);
            settle(&agents);
            assert_eq!(agents.route_for("www.googleapis.com"), None);
            assert!(
                agents.lock().script.discovery.read.is_none(),
                "one read in an interval"
            );
            clock.advance(RECHECK);
        }
        server.join().expect("each interval reads the address");
        assert_eq!(told(), [NOTHING_DISCOVERED], "one line for the state");
        // The device joins a network with no discovery: no request went
        // through a proxy, so there is nothing to tell.
        system.set(HttpsProxy::None);
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(told(), Vec::<String>::new());
        assert_eq!(warned(), Vec::<String>::new());
    }

    #[test]
    fn a_discovered_script_is_followed_while_it_is_there() {
        let there = || answer("200 OK", PROXY_SCRIPT.as_bytes());
        let (address, server) = serve_answers(vec![
            there(),
            there(),
            answer("404 Not Found", b""),
            there(),
        ]);
        let clock = TestClock::new();
        let (agents, _system) = following(discovered_at(address), &clock);
        let proxy = Some(route("proxy.example:3128", &[]));
        // The first read holds its request. In each interval after it the
        // first request starts a read, and the next one takes what it
        // gave.
        for (first, next, lines) in [
            (&proxy, &proxy, &[DISCOVERED][..]),
            (&proxy, &proxy, &[]),
            (&proxy, &None, &[NOTHING_DISCOVERED]),
            (&None, &proxy, &[DISCOVERED]),
        ] {
            assert_eq!(&agents.route_for("www.googleapis.com"), first);
            settle(&agents);
            assert_eq!(&agents.route_for("www.googleapis.com"), next);
            assert_eq!(told(), lines);
            clock.advance(RECHECK);
        }
        server.join().expect("server");
        assert_eq!(warned(), Vec::<String>::new());
    }

    #[test]
    fn an_address_that_the_user_set_keeps_its_warning_after_a_discovered_one() {
        let missing = || answer("404 Not Found", b"");
        let (address, server) = serve_answers(vec![missing(), missing(), missing()]);
        let clock = TestClock::new();
        let (agents, system) = following(discovered_at(address), &clock);
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(told(), [NOTHING_DISCOVERED]);
        assert_eq!(warned(), Vec::<String>::new());

        system.set(script(
            ScriptSource::Url(format!("http://{address}/proxy.pac")),
            &[],
        ));
        clock.advance(RECHECK);
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(
            told(),
            ["Requests follow a proxy auto-configuration script"]
        );
        let lines = warned();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("The proxy auto-configuration script cannot be read"),
            "{lines:?}"
        );

        system.set(script(discovered_at(address), &[]));
        clock.advance(RECHECK);
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(told(), [NOTHING_DISCOVERED]);
        assert_eq!(warned(), Vec::<String>::new());
        assert!(!agents.lock().script.failing);
        server.join().expect("server");
    }

    #[test]
    fn a_page_at_the_discovered_address_is_no_script() {
        let (address, server) = serve_answers(vec![answer(
            "200 OK",
            b"<html><body>Sign in to this network</body></html>",
        )]);
        let runs = Runs::default();
        let system = Arc::new(
            FixedProxySettings::new(script(discovered_at(address), &[])).with_runner({
                let runs = runs.clone();
                move |_, host| {
                    runs.record(host);
                    Some(ScriptAnswer::Failed("a syntax error".to_string()))
                }
            }),
        );
        let agents = Agents::new(host_with(&system, &TestClock::new()));
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        server.join().expect("server");
        assert_eq!(told(), [NOTHING_DISCOVERED]);
        assert_eq!(warned(), Vec::<String>::new());
        assert!(runs.hosts().is_empty(), "the system runs no page");
    }

    #[test]
    fn a_silent_server_of_discovery_holds_a_request_one_time() {
        let (address, _connection, stop, server) = serve_when_told(Vec::new());
        let limit = Duration::from_millis(50);
        let clock = TestClock::new();
        let (mut agents, _system) = following(discovered_at(address), &clock);
        agents.host.discovery_wait = limit;
        let started = Instant::now();
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert!(started.elapsed() >= limit, "the first read gets the limit");
        agents.host.discovery_wait = Duration::MAX;
        for _ in 0..3 {
            assert_eq!(agents.route_for("www.googleapis.com"), None);
            clock.advance(RECHECK);
        }
        assert!(
            agents.lock().script.reading.load(Ordering::SeqCst),
            "no request waited for the end of the read"
        );
        assert_eq!(told(), [NOTHING_DISCOVERED]);
        assert_eq!(warned(), Vec::<String>::new());
        drop(stop);
        server.join().expect("server");
    }

    #[test]
    fn a_discovered_script_that_arrives_late_is_used_by_the_next_request() {
        let (address, _connection, go, server) =
            serve_when_told(answer("200 OK", PROXY_SCRIPT.as_bytes()));
        let (mut agents, _system) = following(discovered_at(address), &TestClock::new());
        agents.host.discovery_wait = Duration::ZERO;
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(told(), [NOTHING_DISCOVERED]);
        go.send(()).expect("go");
        server.join().expect("server");
        settle(&agents);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            Some(route("proxy.example:3128", &[]))
        );
        assert_eq!(told(), [DISCOVERED]);
        assert_eq!(warned(), Vec::<String>::new());
    }

    #[test]
    fn a_silent_server_of_discovery_does_not_hold_up_the_next_setting() {
        let (silent, _connection, stop, silent_server) = serve_when_told(Vec::new());
        let (address, server) = serve_answers(vec![answer("200 OK", PROXY_SCRIPT.as_bytes())]);
        let clock = TestClock::new();
        let (mut agents, system) = following(discovered_at(silent), &clock);
        agents.host.discovery_wait = Duration::ZERO;
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        // The read of the silent server is still on its way.
        system.set(script(
            ScriptSource::Url(format!("http://{address}/proxy.pac")),
            &[],
        ));
        clock.advance(RECHECK);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            Some(route("proxy.example:3128", &[]))
        );
        assert_eq!(warned(), Vec::<String>::new());
        server.join().expect("server");
        drop(stop);
        silent_server.join().expect("the silent server");
    }

    #[test]
    fn a_late_answer_of_a_discovered_script_that_is_gone_is_not_used() {
        let (address, server) = serve_answers(vec![
            answer("200 OK", PROXY_SCRIPT.as_bytes()),
            answer("404 Not Found", b""),
        ]);
        let clock = TestClock::new();
        let runs = Runs::default();
        let system = Arc::new(
            FixedProxySettings::new(script(discovered_at(address), &[])).with_runner({
                let runs = runs.clone();
                move |_, host| {
                    runs.record(host);
                    (runs.hosts().len() == 1).then(|| through("proxy.example", 3128))
                }
            }),
        );
        let agents = Agents::new(host_with(&system, &clock));
        assert!(agents.route_for("www.googleapis.com").is_some());
        clock.advance(RECHECK);
        // This request starts the read that finds nothing, and its run
        // of the last text stays open.
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        settle(&agents);
        server.join().expect("server");
        system.answer_held(&through("proxy.example", 3128));
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(runs.hosts().len(), 2);
    }

    #[test]
    fn a_pause_of_another_script_says_nothing_of_a_discovered_address() {
        let clock = TestClock::new();
        // The run of this script never answers, so no script is read or
        // run for an hour.
        let system = Arc::new(
            FixedProxySettings::new(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]))
                .with_runner(|_, _| None),
        );
        let agents = Agents::new(host_with(&system, &clock));
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert_eq!(warned().len(), 1);
        let join = |setting| {
            system.set(setting);
            clock.advance(RECHECK);
            assert_eq!(agents.route_for("www.googleapis.com"), None);
            told()
        };
        join(HttpsProxy::None);
        // Nothing reads this address.
        let discovered = ScriptSource::Discovered("http://wpad.example/wpad.dat".to_string());
        assert_eq!(join(script(discovered, &[])), Vec::<String>::new());
        assert_eq!(join(HttpsProxy::None), Vec::<String>::new());
        assert_eq!(warned(), Vec::<String>::new());
    }

    #[test]
    fn a_request_waits_for_the_script_that_the_user_set() {
        let (address, connection, go, server) =
            serve_when_told(answer("200 OK", PROXY_SCRIPT.as_bytes()));
        let source = ScriptSource::Url(format!("http://{address}/proxy.pac"));
        let (mut agents, _system) = following(source, &TestClock::new());
        agents.host.discovery_wait = Duration::ZERO;
        let request = std::thread::spawn(move || agents.route_for("www.googleapis.com"));
        connection.recv().expect("the read reaches the server");
        go.send(()).expect("go");
        assert_eq!(
            request.join().expect("request"),
            Some(route("proxy.example:3128", &[]))
        );
        server.join().expect("server");
    }

    #[test]
    fn a_script_that_is_not_read_in_time_gives_direct_requests() {
        // A server that takes the connection and never answers, as a
        // host whose name or answer never comes.
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let held = listener.accept();
            let _ = stopped.recv();
            drop(held);
        });
        let clock = TestClock::new();
        let runs = Runs::default();
        let system = Arc::new(
            FixedProxySettings::new(script(
                ScriptSource::Url(format!("http://{address}/proxy.pac")),
                &[],
            ))
            .with_runner({
                let runs = runs.clone();
                move |_, host| {
                    runs.record(host);
                    Some(through("proxy.example", 3128))
                }
            }),
        );
        let agents = Agents::new(Host {
            script_read_timeout: Duration::from_millis(50),
            ..host_with(&system, &clock)
        });
        assert_eq!(agents.route_for("www.googleapis.com"), None);
        assert!(agents.lock().script.failing);
        clock.advance(RECHECK);
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            None,
            "no second read while the first is on its way"
        );
        stop.send(()).expect("stop");
        server.join().expect("server");
        assert!(runs.hosts().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_script_in_a_file_of_this_device_is_read() {
        let folder = tempfile::tempdir().expect("folder");
        let file = folder.path().join("proxy settings.pac");
        std::fs::write(&file, PROXY_SCRIPT).expect("script");
        let runs = Arc::new(Mutex::new(Vec::<String>::new()));
        let system = Arc::new(
            FixedProxySettings::new(script(
                ScriptSource::Url(format!(
                    "file://{}",
                    file.display().to_string().replace(' ', "%20")
                )),
                &[],
            ))
            .with_runner({
                let runs = runs.clone();
                move |text, _| {
                    runs.lock().expect("runs").push(text.to_string());
                    Some(through("proxy.example", 3128))
                }
            }),
        );
        let agents = Agents::new(host_with(&system, &TestClock::new()));
        assert_eq!(
            agents.route_for("www.googleapis.com"),
            Some(route("proxy.example:3128", &[]))
        );
        assert_eq!(*runs.lock().expect("runs"), [PROXY_SCRIPT.to_string()]);
    }

    #[test]
    fn one_request_runs_the_script_while_the_others_wait_for_its_answer() {
        let (entered, entry) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let runs = Runs::default();
        let system = Arc::new(
            FixedProxySettings::new(script(ScriptSource::Text(PROXY_SCRIPT.to_string()), &[]))
                .with_runner({
                    let runs = runs.clone();
                    move |_, host| {
                        runs.record(host);
                        entered.send(()).expect("entered");
                        released.lock().expect("gate").recv().expect("released");
                        Some(through("proxy.example", 3128))
                    }
                }),
        );
        let agents = Arc::new(Agents::new(host_with(&system, &TestClock::new())));
        let request = |agents: &Arc<Agents>| {
            let agents = agents.clone();
            std::thread::spawn(move || agents.route_for("www.googleapis.com"))
        };
        let first = request(&agents);
        entry.recv().expect("the first request runs the script");
        let second = request(&agents);
        // The state is free while the script runs: the second request
        // waits for the answer with no lock held.
        while agents.lock().script.waiting == 0 {
            std::thread::yield_now();
        }
        release.send(()).expect("release");
        let proxy = Some(route("proxy.example:3128", &[]));
        assert_eq!(first.join().expect("first"), proxy);
        assert_eq!(second.join().expect("second"), proxy);
        assert_eq!(runs.hosts(), ["www.googleapis.com"]);
    }

    #[test]
    fn a_transport_failure_names_no_part_of_the_url() {
        // A closed port of this device: the request fails before any
        // byte goes out, and nothing leaves the device.
        let transport = NativeHttpTransport::on(host(|| None));
        let refused = transport
            .execute(HttpRequest {
                method: "GET",
                url: "https://127.0.0.1:9/drive/v3/files/the-file-id?q=name%3D%27diary.txt%27"
                    .to_string(),
                headers: Vec::new(),
                body: Arc::new(Vec::new()),
            })
            .expect_err("a closed port");
        assert!(!refused.message.is_empty());
        assert_eq!(refused.class, "Connection Failed");
        assert!(
            !refused.lasting,
            "a closed port can open: {}",
            refused.message
        );
        for part in ["127.0.0.1", "the-file-id", "diary", "drive/v3"] {
            for words in [&refused.message, &refused.class] {
                assert!(!words.contains(part), "{part} in {words:?}");
            }
        }
    }

    #[test]
    fn a_header_that_cannot_be_sent_names_no_part_of_its_value() {
        // A sign-in with a line break at its end: the request fails
        // before a byte leaves the device, and fails again until the
        // sign-in is another one.
        let transport = NativeHttpTransport::on(host(|| None));
        let refused = transport
            .execute(HttpRequest {
                method: "GET",
                url: "https://127.0.0.1:9/drive/v3/about".to_string(),
                headers: vec![(
                    "Authorization".to_string(),
                    "Bearer ya29.test-token\n".to_string(),
                )],
                body: Arc::new(Vec::new()),
            })
            .expect_err("a header with a line break");
        assert!(refused.lasting, "{}", refused.message);
        // Tried again as every transport failure is, and lasting.
        let failure = refused.provider_error("Drive API unreachable");
        assert_eq!(failure.kind, vapor_shared::ProviderErrorKind::Transient);
        assert!(!failure.passes());
        for part in ["ya29", "test-token", "Bearer", "Authorization"] {
            assert!(
                !refused.message.contains(part),
                "{part} in {:?}",
                refused.message
            );
        }
    }

    #[test]
    fn a_redirect_that_cannot_be_followed_names_no_part_of_its_address() {
        use std::io::{BufRead, BufReader, Write};
        // A server of this device sends the request on to an address
        // that cannot be read, as a portal of a network can.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            let mut reader = BufReader::new(stream.try_clone().expect("stream"));
            let mut line = String::new();
            while reader.read_line(&mut line).expect("line") > 2 {
                line.clear();
            }
            stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\n\
                      Location: http://[upload-host/the-file-id?upload_id=the-session\r\n\
                      Content-Length: 0\r\n\r\n",
                )
                .expect("answer");
        });
        let transport = NativeHttpTransport::on(host(|| None));
        let refused = transport
            .execute(HttpRequest {
                method: "GET",
                url: format!("http://{address}/drive/v3/files/the-file-id"),
                headers: Vec::new(),
                body: Arc::new(Vec::new()),
            })
            .expect_err("a redirect that cannot be read");
        server.join().expect("server");
        assert!(refused.lasting, "{}", refused.message);
        assert_eq!(refused.message, "Bad URL");
    }

    #[test]
    fn an_answer_of_another_server_counts_only_where_it_may() {
        use std::io::{BufRead, BufReader, Write};
        // Answers two requests with `answer`.
        let serve = |answer: String| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
            let address = listener.local_addr().expect("address");
            let server = std::thread::spawn(move || {
                for _ in 0..2 {
                    let (mut stream, _) = listener.accept().expect("request");
                    let mut reader = BufReader::new(stream.try_clone().expect("stream"));
                    let mut line = String::new();
                    while reader.read_line(&mut line).expect("line") > 2 {
                        line.clear();
                    }
                    stream.write_all(answer.as_bytes()).expect("answer");
                }
            });
            (address, server)
        };
        let end = "Content-Length: 0\r\nConnection: close\r\n\r\n";
        let (other, second) = serve(format!("HTTP/1.1 200 OK\r\n{end}"));
        let (address, first) = serve(format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{other}/there\r\n{end}"
        ));
        let transport = NativeHttpTransport::on(host(|| None));
        let request = HttpRequest {
            method: "GET",
            url: format!("http://{address}/a"),
            headers: Vec::new(),
            body: Arc::new(Vec::new()),
        };
        let answer = transport.execute(request.clone()).expect("an answer");
        assert_eq!(answer.status, 200);
        let refused = transport.execute_there(request).expect_err("sent on");
        assert_eq!(refused.message, "another server answered");
        first.join().expect("server");
        second.join().expect("server");
    }

    #[test]
    fn an_answer_cut_in_a_header_names_no_byte_of_it() {
        use std::io::{BufRead, BufReader, Write};
        // A server of this device ends the answer in the middle of the
        // line that names an upload session.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            let mut reader = BufReader::new(stream.try_clone().expect("stream"));
            let mut line = String::new();
            while reader.read_line(&mut line).expect("line") > 2 {
                line.clear();
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\n\
                      Location: http://upload-host/the-file-id?upload_id=the-session",
                )
                .expect("answer");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("end of the answer");
        });
        let transport = NativeHttpTransport::on(host(|| None));
        let cut = transport
            .execute(HttpRequest {
                method: "POST",
                url: format!("http://{address}/upload/drive/v3/files"),
                headers: Vec::new(),
                body: Arc::new(Vec::new()),
            })
            .expect_err("an answer that ends in a header");
        server.join().expect("server");
        assert!(!cut.message.is_empty());
        assert!(!cut.lasting, "a cut answer can come whole: {}", cut.message);
        for part in ["upload-host", "the-file-id", "upload_id", "the-session"] {
            let bytes = format!("{:?}", part.as_bytes());
            let bytes = bytes.trim_start_matches('[').trim_end_matches(']');
            assert!(
                !cut.message.contains(part) && !cut.message.contains(bytes),
                "{part} in {:?}",
                cut.message
            );
        }
    }

    #[test]
    fn a_host_that_a_bypass_rule_names_goes_around_the_proxy() {
        let agents = Agents::new(host(|| {
            Some(route("proxy.example:3128", &["*.local", "direct.example"]))
        }));
        assert!(through_a_proxy(&agents, "www.googleapis.com"));
        assert!(!through_a_proxy(&agents, "nas.local"));
        assert!(!through_a_proxy(&agents, "direct.example"));
    }

    #[test]
    fn a_proxy_of_a_kind_the_transport_cannot_speak_to_is_not_used() {
        // `ALL_PROXY=socks5://...` is a common setting of a shell. An
        // agent for it would fail every request; the host connected
        // directly before Vapor read the variable.
        for address in [
            "socks5://127.0.0.1:1080",
            "socks5h://127.0.0.1:1080",
            "https://proxy.example:443",
        ] {
            let agents = Agents::new(host(move || Some(route(address, &[]))));
            assert!(!through_a_proxy(&agents, "www.googleapis.com"), "{address}");
        }
        let agents = Agents::new(host(|| Some(route("http://proxy.example:3128", &[]))));
        assert!(through_a_proxy(&agents, "www.googleapis.com"));
    }

    #[test]
    fn a_name_in_no_proxy_covers_the_hosts_under_it() {
        let rules =
            ProxyRoute::rules_of_no_proxy("googleapis.com, .corp.example ,*.local,,10.0.0.1");
        let route = ProxyRoute::new("proxy.example:3128", rules);
        for host in [
            "googleapis.com",
            "www.googleapis.com",
            "api.corp.example",
            "nas.local",
            "10.0.0.1",
        ] {
            assert!(!route.applies_to(host), "{host} goes around the proxy");
        }
        for host in ["notgoogleapis.com", "example.org"] {
            assert!(route.applies_to(host), "{host} goes through the proxy");
        }
        assert!(
            !ProxyRoute::new("proxy.example:3128", ProxyRoute::rules_of_no_proxy("*"))
                .applies_to("any.example")
        );
    }

    #[test]
    fn a_proxy_address_is_shown_with_no_user_and_no_password() {
        assert_eq!(
            route("http://sam:s3cret@proxy.example:3128", &[]).shown(),
            "http://proxy.example:3128"
        );
        assert_eq!(
            route("proxy.example:3128", &[]).shown(),
            "http://proxy.example:3128"
        );
        assert!(
            !format!("{:?}", route("http://sam:s3cret@proxy.example:3128", &[])).contains("s3cret"),
            "the debug form holds no password"
        );
    }

    #[test]
    fn the_host_of_a_url_is_what_a_bypass_rule_is_matched_on() {
        for (url, host) in [
            (
                "https://www.googleapis.com/drive/v3/files?q=x",
                "www.googleapis.com",
            ),
            (
                "https://oauth2.googleapis.com:443/token",
                "oauth2.googleapis.com",
            ),
            ("http://user:pass@proxy.example:3128", "proxy.example"),
            ("https://host.example", "host.example"),
        ] {
            assert_eq!(host_of(url), host, "{url}");
        }
    }

    #[test]
    fn the_transport_trusts_the_shipped_authorities_whatever_the_system_holds() {
        // The system store adds to the list and never replaces it: a
        // host whose store cannot be read still reaches the cloud.
        assert!(trusted_roots().len() >= webpki_roots::TLS_SERVER_ROOTS.len());
    }
}

#[cfg(any(test, feature = "scripted-transport"))]
pub use scripted::ScriptedHttpTransport;

/// The scripted transport, a test double. It is compiled for the tests
/// of this crate, and for the tests of a crate that turns on the
/// `scripted-transport` feature under its `[dev-dependencies]`. No
/// build that ships turns the feature on, so the shipped library
/// carries no fake.
#[cfg(any(test, feature = "scripted-transport"))]
mod scripted {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::{HttpRequest, HttpResponse, HttpTransport, HttpTransportError};

    /// The class of a failure that a test scripts.
    pub const SCRIPTED_FAILURE: &str = "Scripted Failure";

    /// Work that runs when the request of its number has its answer.
    type Hook = (usize, Box<dyn FnOnce() + Send>);

    /// Scripted transport for tests: responses are consumed in order, and
    /// every request is recorded for assertions.
    #[derive(Default)]
    pub struct ScriptedHttpTransport {
        responses: Mutex<VecDeque<Result<HttpResponse, String>>>,
        requests: Mutex<Vec<HttpRequest>>,
        hook: Mutex<Option<Hook>>,
    }

    /// The logger of the test program refuses a line with one of them. A
    /// short id of a test (`a`, `docs`) is a word of other lines too.
    fn note_the_ids(body: &[u8]) {
        let text = String::from_utf8_lossy(body);
        for rest in text.split("\"id\":").skip(1) {
            let id = rest.trim_start().strip_prefix('"');
            let id = id.and_then(|id| id.split('"').next()).unwrap_or_default();
            if id.len() > 5 && id.contains(['-', '_']) {
                vapor_shared::logging::given_out::note(id);
            }
        }
    }

    impl ScriptedHttpTransport {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn push_response(&self, status: u16, body: impl Into<Vec<u8>>) {
            self.push_response_with_headers(status, body, Vec::new());
        }

        pub fn push_response_with_headers(
            &self,
            status: u16,
            body: impl Into<Vec<u8>>,
            headers: Vec<(String, String)>,
        ) {
            let body = body.into();
            note_the_ids(&body);
            self.responses
                .lock()
                .expect("scripted transport mutex")
                .push_back(Ok(HttpResponse {
                    status,
                    headers,
                    body,
                }));
        }

        pub fn push_transport_error(&self, message: impl Into<String>) {
            self.responses
                .lock()
                .expect("scripted transport mutex")
                .push_back(Err(message.into()));
        }

        pub fn recorded_requests(&self) -> Vec<HttpRequest> {
            self.requests
                .lock()
                .expect("scripted transport mutex")
                .clone()
        }

        /// Runs `hook` when the `nth` request from now has its answer,
        /// before the caller gets it: what another thread does while
        /// that request runs. The hook may send requests of its own.
        pub fn while_request_runs(&self, nth: usize, hook: impl FnOnce() + Send + 'static) {
            let due = self
                .requests
                .lock()
                .expect("scripted transport mutex")
                .len()
                + nth;
            *self.hook.lock().expect("scripted transport mutex") = Some((due, Box::new(hook)));
        }
    }

    impl HttpTransport for ScriptedHttpTransport {
        fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
            let sent = {
                let mut requests = self.requests.lock().expect("scripted transport mutex");
                requests.push(request);
                requests.len()
            };
            let answer = self
                .responses
                .lock()
                .expect("scripted transport mutex")
                .pop_front();
            let hook = {
                let mut hook = self.hook.lock().expect("scripted transport mutex");
                if hook.as_ref().is_some_and(|(due, _)| *due == sent) {
                    hook.take()
                } else {
                    None
                }
            };
            if let Some((_, hook)) = hook {
                hook();
            }
            match answer {
                Some(Ok(response)) => Ok(response),
                Some(Err(message)) => Err(HttpTransportError::new(SCRIPTED_FAILURE, message)),
                None => Err(HttpTransportError::new(
                    SCRIPTED_FAILURE,
                    "scripted transport ran out of responses",
                )),
            }
        }
    }
}
