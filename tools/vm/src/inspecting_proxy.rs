//! A proxy that inspects TLS, for the real check of the HTTP transport
//! in a Tier VM guest: `vapor-inspecting-proxy`.
//!
//! It does what the proxy of an office network that inspects traffic
//! does. It answers `CONNECT <host>:443`, ends TLS with a certificate
//! that an authority of the guest signed, and opens TLS of its own to
//! the host, which it checks against the authorities that ship with
//! Vapor. A client gets through only when it trusts the authority of the
//! guest.
//!
//! The traffic of a test account passes through it in clear, so what it
//! keeps is bounded: one line for each tunnel, with the time, the host
//! of the `CONNECT` line, the bytes each way, and how the tunnel ended
//! in fixed words. It reads the bytes inside a tunnel as bytes only, and
//! never writes or prints a header, a path, a query, a body, or a token.
//! An error of TLS or of the network becomes one of the fixed words, so
//! no text of the other side reaches the record.
//!
//! It runs only in a guest: it refuses to start on a machine that is
//! not a virtual Mac.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};

use crate::service_contract::refusal;

pub const PROGRAM: &str = "vapor-inspecting-proxy";

/// The longest head of a `CONNECT` request that it reads.
const HEAD_MAX_BYTES: usize = 8 * 1024;

/// A tunnel with no byte either way for this long ends.
const IDLE_LIMIT: Duration = Duration::from_secs(600);

/// How long it connects to a host before it gives up.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Fails unless this machine is a virtual Mac.
pub fn check_machine() -> Result<(), String> {
    let os = std::env::consts::OS;
    let sysctl = |name: &str| {
        std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", name])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let (hypervisor, model) = if os == "macos" {
        (sysctl("kern.hv_vmm_present"), sysctl("hw.model"))
    } else {
        (None, None)
    };
    match refusal(os, hypervisor.as_deref(), model.as_deref()) {
        None => Ok(()),
        Some(reason) => Err(format!(
            "{PROGRAM} sees the traffic of a test account in clear, so it runs only \
             inside a guest of Tier VM, and {reason}"
        )),
    }
}

/// How a tunnel ended, in fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Either side closed it after the two handshakes.
    Closed,
    /// The request was not `CONNECT` to a host name on port 443.
    NotATunnel,
    /// The host could not be reached, or its certificate did not check.
    HostRefused,
    /// The client refused the certificate of the guest's authority, or
    /// broke TLS.
    ClientRefused,
    /// A side failed after the handshakes.
    Broken,
    /// No byte either way for the idle limit.
    Idle,
}

impl End {
    fn words(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::NotATunnel => "not a tunnel",
            Self::HostRefused => "host refused",
            Self::ClientRefused => "client refused",
            Self::Broken => "broken",
            Self::Idle => "idle",
        }
    }
}

/// The record of one tunnel.
#[derive(Debug, PartialEq, Eq)]
pub struct Tunnel {
    /// When it started, in milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// The host of the `CONNECT` line, or empty when there was none.
    pub host: String,
    /// The bytes from the client to the host, after TLS.
    pub up: u64,
    /// The bytes from the host to the client, after TLS.
    pub down: u64,
    pub millis: u64,
    pub end: End,
}

impl Tunnel {
    /// One line of JSON: the time, the host, the counts, and the end.
    pub fn line(&self) -> String {
        serde_json::json!({
            "startedMs": self.started_ms,
            "host": self.host,
            "up": self.up,
            "down": self.down,
            "ms": self.millis,
            "end": self.end.words(),
        })
        .to_string()
    }
}

/// The host of a `CONNECT` request to port 443, from the head of the
/// request. Only a host name of letters, digits, dots, and hyphens
/// counts, so the record can hold nothing else.
pub fn tunnel_host(head: &str) -> Option<String> {
    let mut words = head.lines().next()?.split_whitespace();
    if words.next()? != "CONNECT" {
        return None;
    }
    let (host, port) = words.next()?.rsplit_once(':')?;
    let name = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-');
    (name && port == "443").then(|| host.to_ascii_lowercase())
}

/// What the proxy needs for each tunnel.
pub struct Proxy {
    /// TLS toward the client, with the certificate of the guest.
    toward_client: Arc<rustls::ServerConfig>,
    /// TLS toward the host, with the authorities that ship with Vapor.
    toward_host: Arc<rustls::ClientConfig>,
    /// Where every tunnel goes in a test; `None` is the host of the
    /// tunnel on port 443.
    upstream: Option<std::net::SocketAddr>,
    record: Mutex<File>,
}

impl Proxy {
    /// `certificate` and `key` are DER: a certificate for the hosts that
    /// the check reaches, signed by the guest's authority, and its
    /// PKCS #8 key.
    pub fn new(certificate: Vec<u8>, key: Vec<u8>, record: File) -> Result<Self, String> {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        Self::build(certificate, key, record, roots, None)
    }

    fn build(
        certificate: Vec<u8>,
        key: Vec<u8>,
        record: File,
        roots: rustls::RootCertStore,
        upstream: Option<std::net::SocketAddr>,
    ) -> Result<Self, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let versions = [&rustls::version::TLS12, &rustls::version::TLS13];
        let toward_client = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&versions)
            .map_err(|error| error.to_string())?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(certificate)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
            )
            .map_err(|error| format!("the certificate or its key: {error}"))?;
        let toward_host = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions)
            .map_err(|error| error.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            toward_client: Arc::new(toward_client),
            toward_host: Arc::new(toward_host),
            upstream,
            record: Mutex::new(record),
        })
    }

    /// Serves each connection on a thread of its own, for ever.
    pub fn serve(self: Arc<Self>, listener: TcpListener) {
        for client in listener.incoming().flatten() {
            let proxy = self.clone();
            std::thread::spawn(move || {
                let tunnel = proxy.tunnel(client);
                proxy.write(&tunnel);
            });
        }
    }

    fn write(&self, tunnel: &Tunnel) {
        let mut record = self
            .record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = writeln!(record, "{}", tunnel.line());
        let _ = record.flush();
    }

    fn tunnel(&self, mut client: TcpStream) -> Tunnel {
        let started = Instant::now();
        let mut tunnel = Tunnel {
            started_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
            host: String::new(),
            up: 0,
            down: 0,
            millis: 0,
            end: End::NotATunnel,
        };
        let _ = client.set_read_timeout(Some(CONNECT_TIMEOUT));
        let host = head_of(&mut client).as_deref().and_then(tunnel_host);
        tunnel.end = match host {
            None => {
                let _ = client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n");
                End::NotATunnel
            }
            Some(host) => {
                tunnel.host = host.clone();
                self.relay(client, &host, &mut tunnel)
            }
        };
        tunnel.millis = started.elapsed().as_millis() as u64;
        tunnel
    }

    /// Opens TLS to the host, answers the client, and moves the bytes
    /// of the two TLS sessions until one side ends.
    fn relay(&self, mut client: TcpStream, host: &str, tunnel: &mut Tunnel) -> End {
        let upstream = match self.upstream {
            Some(address) => TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).ok(),
            None => connect(host),
        };
        let Some(mut upstream) = upstream else {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            return End::HostRefused;
        };
        let Ok(name) = ServerName::try_from(host.to_string()) else {
            return End::HostRefused;
        };
        let (Ok(toward_host), Ok(toward_client)) = (
            rustls::ClientConnection::new(self.toward_host.clone(), name),
            rustls::ServerConnection::new(self.toward_client.clone()),
        ) else {
            return End::Broken;
        };
        let mut toward_host = rustls::Connection::Client(toward_host);
        let mut toward_client = rustls::Connection::Server(toward_client);
        if client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .is_err()
            || client.set_nonblocking(true).is_err()
            || upstream.set_nonblocking(true).is_err()
        {
            return End::Broken;
        }
        let mut buffer = vec![0_u8; 16 * 1024];
        let mut last_byte = Instant::now();
        let mut pause = Duration::from_millis(1);
        let end = loop {
            let mut moved = false;
            match pump(
                &mut client,
                &mut toward_client,
                &mut toward_host,
                &mut buffer,
            ) {
                Pump::Moved(bytes) => {
                    tunnel.up += bytes;
                    moved |= bytes > 0;
                }
                Pump::Ended(bytes) => {
                    tunnel.up += bytes;
                    break End::Closed;
                }
                Pump::Failed if toward_client.is_handshaking() => break End::ClientRefused,
                Pump::Failed => break End::Broken,
            }
            match pump(
                &mut upstream,
                &mut toward_host,
                &mut toward_client,
                &mut buffer,
            ) {
                Pump::Moved(bytes) => {
                    tunnel.down += bytes;
                    moved |= bytes > 0;
                }
                Pump::Ended(bytes) => {
                    tunnel.down += bytes;
                    break End::Closed;
                }
                Pump::Failed if toward_host.is_handshaking() => break End::HostRefused,
                Pump::Failed => break End::Broken,
            }
            if flush(&mut toward_client, &mut client).is_err()
                || flush(&mut toward_host, &mut upstream).is_err()
            {
                break End::Broken;
            }
            if moved {
                last_byte = Instant::now();
                pause = Duration::from_millis(1);
            } else if last_byte.elapsed() > IDLE_LIMIT {
                break End::Idle;
            } else {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(20));
            }
        };
        // What one side sent before it ended still reaches the other.
        toward_client.send_close_notify();
        toward_host.send_close_notify();
        let _ = flush(&mut toward_client, &mut client);
        let _ = flush(&mut toward_host, &mut upstream);
        end
    }
}

enum Pump {
    /// The bytes of clear text that moved to the other session.
    Moved(u64),
    /// The side closed, after the bytes of clear text that moved.
    Ended(u64),
    Failed,
}

/// Reads what `socket` has for `from`, and moves the clear text of it
/// into `to`. An error that only says "nothing now" is no failure.
fn pump(
    socket: &mut TcpStream,
    from: &mut rustls::Connection,
    to: &mut rustls::Connection,
    buffer: &mut [u8],
) -> Pump {
    match from.read_tls(socket) {
        Ok(0) => return Pump::Ended(0),
        Ok(_) => {
            if from.process_new_packets().is_err() {
                // The alert that says why goes out before the close.
                let _ = from.write_tls(socket);
                return Pump::Failed;
            }
        }
        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
        Err(_) => return Pump::Failed,
    }
    let mut moved = 0;
    loop {
        match from.reader().read(buffer) {
            Ok(0) => return Pump::Ended(moved),
            Ok(count) => {
                if to.writer().write_all(&buffer[..count]).is_err() {
                    return Pump::Failed;
                }
                moved += count as u64;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Pump::Moved(moved),
            Err(_) => return Pump::Failed,
        }
    }
}

/// Writes what `session` has for `socket`, while the socket takes it.
fn flush(session: &mut rustls::Connection, socket: &mut TcpStream) -> std::io::Result<()> {
    while session.wants_write() {
        match session.write_tls(socket) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn connect(host: &str) -> Option<TcpStream> {
    use std::net::ToSocketAddrs;
    (host, 443)
        .to_socket_addrs()
        .ok()?
        .find_map(|address| TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).ok())
}

/// The head of a request, read one byte at a time, so no byte of TLS
/// after it is taken, and no longer than the cap.
fn head_of(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0_u8];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= HEAD_MAX_BYTES || stream.read(&mut byte).ok()? != 1 {
            return None;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tunnel_names_a_host_on_port_443_and_nothing_else() {
        assert_eq!(
            tunnel_host("CONNECT www.googleapis.com:443 HTTP/1.1\r\nHost: x\r\n\r\n").as_deref(),
            Some("www.googleapis.com")
        );
        for head in [
            "GET http://www.googleapis.com/drive/v3/files?q=x HTTP/1.1\r\n\r\n",
            "CONNECT www.googleapis.com:80 HTTP/1.1\r\n\r\n",
            "CONNECT user:token@www.googleapis.com:443 HTTP/1.1\r\n\r\n",
            "CONNECT www.googleapis.com/path:443 HTTP/1.1\r\n\r\n",
            "CONNECT :443 HTTP/1.1\r\n\r\n",
            "",
        ] {
            assert_eq!(tunnel_host(head), None, "{head:?}");
        }
    }

    use std::net::SocketAddr;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    /// The test authority of the transport's tests, and its certificate
    /// for `cloud.test`.
    const AUTHORITY: &[u8] =
        include_bytes!("../../../core/providers/tests/fixtures/tls/authority.test.der");
    const CLOUD: &[u8] =
        include_bytes!("../../../core/providers/tests/fixtures/tls/cloud.test.der");
    const CLOUD_KEY: &[u8] =
        include_bytes!("../../../core/providers/tests/fixtures/tls/cloud.test.key.der");

    fn trusting_the_authority() -> rustls::RootCertStore {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from(AUTHORITY))
            .expect("the test authority");
        roots
    }

    fn versions() -> [&'static rustls::SupportedProtocolVersion; 2] {
        [&rustls::version::TLS12, &rustls::version::TLS13]
    }

    /// A host of this device for `cloud.test`, which answers one request
    /// with `ok`.
    fn cloud() -> (SocketAddr, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(
                rustls::crypto::ring::default_provider().into(),
            )
            .with_protocol_versions(&versions())
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(CLOUD.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(CLOUD_KEY.to_vec())),
            )
            .expect("certificate"),
        );
        let host = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("tunnel");
            let mut tls = rustls::StreamOwned::new(
                rustls::ServerConnection::new(config).expect("tls"),
                stream,
            );
            let mut request = Vec::new();
            let mut byte = [0_u8];
            while !request.ends_with(b"\r\n\r\n") {
                tls.read_exact(&mut byte).expect("request");
                request.push(byte[0]);
            }
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .expect("answer");
            tls.conn.send_close_notify();
            let _ = tls.flush();
        });
        (address, host)
    }

    /// Asks the proxy at `proxy` for a tunnel to `cloud.test` and sends
    /// one request through it, trusting `roots`.
    fn through(proxy: SocketAddr, roots: rustls::RootCertStore) -> std::io::Result<String> {
        let mut stream = TcpStream::connect(proxy)?;
        stream.write_all(b"CONNECT cloud.test:443 HTTP/1.1\r\nHost: cloud.test:443\r\n\r\n")?;
        let head = head_of(&mut stream).unwrap_or_default();
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let config = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_protocol_versions(&versions())
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connection = rustls::ClientConnection::new(
            Arc::new(config),
            ServerName::try_from("cloud.test").expect("name"),
        )
        .expect("tls");
        let mut tls = rustls::StreamOwned::new(connection, stream);
        tls.write_all(b"GET /secret-path?token=ya29.test HTTP/1.1\r\nHost: cloud.test\r\nAuthorization: Bearer ya29.test\r\n\r\n")?;
        let mut answer = Vec::new();
        match tls.read_to_end(&mut answer) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => {}
            Err(error) => return Err(error),
        }
        Ok(String::from_utf8_lossy(&answer).into_owned())
    }

    #[test]
    fn a_client_that_trusts_the_authority_reaches_the_host_and_the_record_keeps_counts_only() {
        let (address, host) = cloud();
        let folder = tempfile::tempdir().expect("folder");
        let record_path = folder.path().join("tunnels.jsonl");
        let record = File::create(&record_path).expect("record");
        let proxy = Arc::new(
            Proxy::build(
                CLOUD.to_vec(),
                CLOUD_KEY.to_vec(),
                record,
                trusting_the_authority(),
                Some(address),
            )
            .expect("proxy"),
        );
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let proxy_address = listener.local_addr().expect("address");
        let (answer, end) = std::thread::scope(|scope| {
            let client = scope.spawn(|| through(proxy_address, trusting_the_authority()));
            let tunnel = proxy.tunnel(listener.accept().expect("client").0);
            proxy.write(&tunnel);
            (client.join().expect("client"), tunnel.end)
        });
        let answer = answer.expect("an answer through the proxy");
        assert!(answer.ends_with("ok"), "{answer}");
        assert_eq!(end, End::Closed);
        host.join().expect("host");
        let record = std::fs::read_to_string(&record_path).expect("record");
        let line: serde_json::Value = serde_json::from_str(record.trim()).expect("one line");
        assert_eq!(line["host"], "cloud.test");
        assert_eq!(line["end"], "closed");
        assert!(
            line["up"].as_u64() > Some(0) && line["down"].as_u64() > Some(0),
            "{line}"
        );
        for part in ["secret-path", "ya29", "Bearer", "token", "GET", "ok"] {
            assert!(!record.contains(part), "{part} in {record}");
        }
    }

    #[test]
    fn a_client_that_does_not_trust_the_authority_is_refused() {
        let folder = tempfile::tempdir().expect("folder");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let (done, end_of_test) = std::sync::mpsc::channel::<()>();
        let host = std::thread::spawn(move || {
            // The proxy reaches the host, which stays silent while the
            // client refuses.
            let accepted = listener.accept();
            let _ = end_of_test.recv();
            drop(accepted);
        });
        let proxy = Proxy::build(
            CLOUD.to_vec(),
            CLOUD_KEY.to_vec(),
            File::create(folder.path().join("tunnels.jsonl")).expect("record"),
            trusting_the_authority(),
            Some(address),
        )
        .expect("proxy");
        let proxy_listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let proxy_address = proxy_listener.local_addr().expect("address");
        let end = std::thread::scope(|scope| {
            let client = scope.spawn(|| through(proxy_address, rustls::RootCertStore::empty()));
            let tunnel = proxy.tunnel(proxy_listener.accept().expect("client").0);
            assert!(client.join().expect("client").is_err());
            tunnel.end
        });
        done.send(()).expect("end of the test");
        host.join().expect("host");
        assert_eq!(end, End::ClientRefused);
    }

    #[test]
    fn the_record_of_a_tunnel_holds_the_time_the_host_and_the_counts() {
        let line = Tunnel {
            started_ms: 1_700_000_000_000,
            host: "www.googleapis.com".to_string(),
            up: 512,
            down: 2048,
            millis: 75,
            end: End::Closed,
        }
        .line();
        let fields: serde_json::Value = serde_json::from_str(&line).expect("one JSON line");
        let mut keys: Vec<&str> = fields
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["down", "end", "host", "ms", "startedMs", "up"]);
        assert_eq!(fields["end"], "closed");
    }
}
