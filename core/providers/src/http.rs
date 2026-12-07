//! Injectable blocking HTTP transport.
//!
//! Cloud providers perform their network I/O through this seam so the
//! whole provider stack is testable offline (`AGENTS.md §9.1`: never
//! contact the real Internet in tests). Production uses the
//! `ureq`-backed [`NativeHttpTransport`]; tests script a
//! `ScriptedHttpTransport`, which a build has only for its tests.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use vapor_platform::ProxySettings as _;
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
        let error = crate::ProviderError::transient(format!("{context}: {}", self.message));
        if self.lasting { error.lasting() } else { error }
    }
}

pub trait HttpTransport: Send + Sync {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError>;
}

/// Production transport over `ureq` (blocking, rustls).
///
/// It trusts the certificate authorities that ship with Vapor and the
/// ones the system trusts, so it works on a network that inspects TLS
/// with an authority of its own. It sends a request through the proxy
/// that the environment or the network settings of the system name
/// ([`ProxyRoute::of_this_host`]).
#[derive(Default)]
pub struct NativeHttpTransport {
    /// Agents of this transport alone, for a test that names its own
    /// proxy. `None` shares the agents of the process.
    own: Option<Arc<Agents>>,
}

impl std::fmt::Debug for NativeHttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeHttpTransport")
            .finish_non_exhaustive()
    }
}

impl NativeHttpTransport {
    /// A transport whose proxy comes from `route`, read again as the
    /// shared one reads the settings of the host.
    #[cfg(test)]
    fn with_route(route: impl Fn() -> Option<ProxyRoute> + Send + Sync + 'static) -> Self {
        Self {
            own: Some(Arc::new(Agents::new(Box::new(route)))),
        }
    }

    fn agents(&self) -> &Agents {
        static SHARED: OnceLock<Agents> = OnceLock::new();
        match &self.own {
            Some(own) => own,
            None => SHARED.get_or_init(|| Agents::new(Box::new(ProxyRoute::of_this_host))),
        }
    }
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
    /// The route this host names. The environment wins: `HTTPS_PROXY`,
    /// then `ALL_PROXY` (each also in lower case), with `NO_PROXY` for
    /// the hosts that go around. That is how a server and a container
    /// say it. Without one, the network settings of the system decide,
    /// where the platform layer can read them.
    pub fn of_this_host() -> Option<Self> {
        let variable = |names: [&str; 2]| {
            names
                .into_iter()
                .filter_map(|name| std::env::var(name).ok())
                .map(|value| value.trim().to_string())
                .find(|value| !value.is_empty())
        };
        if let Some(proxy) = variable(["HTTPS_PROXY", "https_proxy"])
            .or_else(|| variable(["ALL_PROXY", "all_proxy"]))
        {
            let bypass = variable(["NO_PROXY", "no_proxy"])
                .map(|list| Self::rules_of_no_proxy(&list))
                .unwrap_or_default();
            return Some(Self::new(&proxy, bypass));
        }
        let system = vapor_platform::NativeProxySettings::for_current_host().https_proxy()?;
        Some(Self::new(
            &format!("{}:{}", system.host, system.port),
            system.bypass,
        ))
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

/// The agents of a transport: one that connects directly, and one for
/// the proxy that the route names now.
struct Agents {
    route: Box<dyn Fn() -> Option<ProxyRoute> + Send + Sync>,
    direct: ureq::Agent,
    proxied: Mutex<Proxied>,
}

struct Proxied {
    route: Option<ProxyRoute>,
    agent: Option<ureq::Agent>,
    /// When the route is read next.
    due: Instant,
}

impl Agents {
    fn new(route: Box<dyn Fn() -> Option<ProxyRoute> + Send + Sync>) -> Self {
        Self {
            route,
            direct: agent_builder().build(),
            proxied: Mutex::new(Proxied {
                route: None,
                agent: None,
                due: Instant::now(),
            }),
        }
    }

    /// The agent for a request to `host`. The route is read again each
    /// [`constants::provider::HTTP_PROXY_RECHECK_SECONDS`], so a device
    /// that joins or leaves a network with a proxy follows it.
    fn agent_for(&self, host: &str) -> ureq::Agent {
        self.proxied_agent_for(host)
            .unwrap_or_else(|| self.direct.clone())
    }

    /// The agent that sends a request to `host` through the proxy, or
    /// `None` when the request goes directly: no route, a route that
    /// cannot be used, or a host that a bypass rule names.
    fn proxied_agent_for(&self, host: &str) -> Option<ureq::Agent> {
        let mut proxied = self
            .proxied
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if now >= proxied.due {
            proxied.due =
                now + Duration::from_secs(constants::provider::HTTP_PROXY_RECHECK_SECONDS);
            let route = (self.route)();
            if route != proxied.route {
                proxied.agent = route.as_ref().and_then(|route| {
                    if !route.opens_a_tunnel() {
                        // Before Vapor read the setting at all, such a
                        // host connected directly. An agent for a kind
                        // of proxy it cannot speak to would fail every
                        // request.
                        logging::warning(
                            "This kind of proxy is not supported; requests go directly",
                            &[("proxy", route.shown())],
                        );
                        return None;
                    }
                    match ureq::Proxy::new(&route.url) {
                        Ok(proxy) => {
                            logging::info(
                                "Requests go through a proxy",
                                &[("proxy", route.shown())],
                            );
                            Some(agent_builder().proxy(proxy).build())
                        }
                        Err(error) => {
                            logging::warning(
                                "The proxy setting cannot be used; requests go directly",
                                &[("proxy", route.shown()), ("error", in_words(&error))],
                            );
                            None
                        }
                    }
                });
                if route.is_none() && proxied.route.is_some() {
                    logging::info("Requests no longer go through a proxy", &[]);
                }
                proxied.route = route;
            }
        }
        match (&proxied.agent, &proxied.route) {
            (Some(agent), Some(route)) if route.applies_to(host) => Some(agent.clone()),
            _ => None,
        }
    }
}

/// An agent with explicit socket and connect timeouts, and the roots
/// of [`tls_config`]. ureq's default agent leaves read and write
/// timeouts unset ("may block forever on reads"), which on the
/// synchronous provider stack would hold a worker on a stalled
/// connection.
fn agent_builder() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new()
        .tls_config(tls_config())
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

/// TLS for every agent: the certificate authorities that ship with
/// Vapor, and the ones the system trusts. A network that inspects TLS
/// signs each site with an authority of its own, which the
/// administrator of the device put in the trust store of the system;
/// with the shipped list alone every request there fails. The shipped
/// list stays, so a trust store that cannot be read costs nothing.
fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = trusted_roots();
            // The provider is named, as `ureq` names it: with no
            // process-wide default set, the plain builder would panic.
            let config = rustls::ClientConfig::builder_with_provider(
                rustls::crypto::ring::default_provider().into(),
            )
            .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
            .expect("the ring provider has suites for TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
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

/// A failure of `ureq` in words: its kind and the error under it. The
/// message of `ureq` is left out: it can hold the address of the
/// request or of a redirect, and a header that `ureq` refused, with the
/// sign-in in it. Each reaches the error of an intent, the log, and the
/// status of a profile.
fn in_words(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Status(status, _) => format!("HTTP status {status}"),
        ureq::Error::Transport(transport) => {
            let mut words = transport.kind().to_string();
            if let Some(source) = std::error::Error::source(transport) {
                words.push_str(": ");
                words.push_str(&source_in_words(source));
            }
            words
        }
    }
}

/// The error under a failure of `ureq`, an error of input or output in
/// the words of [`io_in_words`].
fn source_in_words(source: &(dyn std::error::Error + 'static)) -> String {
    match source.downcast_ref::<std::io::Error>() {
        Some(io) => io_in_words(io),
        None => source.to_string(),
    }
}

/// An error of input or output that came from `ureq`: the words of its
/// code of the system, the TLS error in it, or only its kind. `ureq`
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
        Some(tls) => tls.to_string(),
        None => io.kind().to_string(),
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
        let agent = self.agents().agent_for(host_of(&request.url));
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
                return Err(HttpTransportError {
                    message: in_words(&error),
                    class: error.kind().to_string(),
                    lasting: lasts(error.kind()),
                });
            }
        };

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
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(address: &str, bypass: &[&str]) -> ProxyRoute {
        ProxyRoute::new(
            address,
            bypass.iter().map(|rule| rule.to_string()).collect(),
        )
    }

    #[test]
    fn a_request_goes_through_the_proxy_that_the_route_names() {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        // A stand-in for a proxy: it reads the first line of what
        // reaches it and refuses the tunnel. It stops when the request
        // is over, so a request that went around it cannot hang the
        // test.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let address = listener.local_addr().expect("address");
        let over = Arc::new(AtomicBool::new(false));
        let request_is_over = over.clone();
        let proxy = std::thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking");
                        let mut first_line = String::new();
                        BufReader::new(&stream)
                            .read_line(&mut first_line)
                            .expect("request line");
                        let _ = stream
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                        return Some(first_line);
                    }
                    Err(_) if request_is_over.load(Ordering::SeqCst) => return None,
                    Err(_) => std::thread::yield_now(),
                }
            }
        });
        let transport = NativeHttpTransport::with_route(move || {
            Some(route(&address.to_string(), &["*.local"]))
        });
        // The target is a closed port of this device: a request that
        // went around the proxy reaches nothing, and no network.
        let refused = transport.execute(HttpRequest {
            method: "GET",
            url: "https://127.0.0.1:9/drive/v3/about".to_string(),
            headers: Vec::new(),
            body: Arc::new(Vec::new()),
        });
        over.store(true, Ordering::SeqCst);
        assert!(refused.is_err(), "the stand-in refuses the tunnel");
        assert_eq!(
            proxy
                .join()
                .expect("proxy thread")
                .as_deref()
                .map(str::trim),
            Some("CONNECT 127.0.0.1:9 HTTP/1.1"),
            "the request asked the proxy for a tunnel to the host"
        );
    }

    #[test]
    fn a_transport_failure_names_no_part_of_the_url() {
        // A closed port of this device: the request fails before any
        // byte goes out, and nothing leaves the device.
        let transport = NativeHttpTransport::with_route(|| None);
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
        let transport = NativeHttpTransport::with_route(|| None);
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
        let transport = NativeHttpTransport::with_route(|| None);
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
        for part in [
            "upload-host",
            "the-file-id",
            "upload_id",
            "the-session",
            "127.0.0.1",
        ] {
            assert!(
                !refused.message.contains(part),
                "{part} in {:?}",
                refused.message
            );
        }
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
        let transport = NativeHttpTransport::with_route(|| None);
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
        let agents = Agents::new(Box::new(|| {
            Some(route("proxy.example:3128", &["*.local", "direct.example"]))
        }));
        assert!(agents.proxied_agent_for("www.googleapis.com").is_some());
        assert!(agents.proxied_agent_for("nas.local").is_none());
        assert!(agents.proxied_agent_for("direct.example").is_none());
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
            let agents = Agents::new(Box::new(move || Some(route(address, &[]))));
            assert!(
                agents.proxied_agent_for("www.googleapis.com").is_none(),
                "{address}"
            );
        }
        let agents = Agents::new(Box::new(|| Some(route("http://proxy.example:3128", &[]))));
        assert!(agents.proxied_agent_for("www.googleapis.com").is_some());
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
            self.responses
                .lock()
                .expect("scripted transport mutex")
                .push_back(Ok(HttpResponse {
                    status,
                    headers,
                    body: body.into(),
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
