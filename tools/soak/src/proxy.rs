//! A proxy on loopback between the daemon and Google Drive, so the
//! `network-cut` fault can take the route of the daemon away and give
//! it back. The daemon alone gets it, through `HTTPS_PROXY` in its own
//! environment: the driver, the other processes of the host, and the
//! settings of the system keep their route. The proxy only carries
//! TLS tunnels (`CONNECT`), so it sees no request and no token.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::Failure;

/// The longest head of a `CONNECT` request that the proxy reads.
const MAX_HEAD: usize = 8 * 1024;
/// How long the proxy waits for the head of a request and for a
/// connection to the host it names.
const WAIT: Duration = Duration::from_secs(30);

pub struct CutProxy {
    address: SocketAddr,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    cut: AtomicBool,
    stopped: AtomicBool,
    next_tunnel: AtomicU64,
    /// Both ends of each open tunnel, so that a cut can close them.
    tunnels: Mutex<BTreeMap<u64, [TcpStream; 2]>>,
    opened: AtomicU64,
    refused: AtomicU64,
}

impl CutProxy {
    /// Starts the proxy on a free port of loopback. `allowed` says
    /// which host and port a tunnel may reach.
    pub fn start(allowed: fn(&str, u16) -> bool) -> Result<Self, Failure> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared::default());
        let accepting = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("soak-cut-proxy".to_string())
            .spawn(move || {
                for client in listener.incoming() {
                    if accepting.stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(client) = client else { continue };
                    let shared = Arc::clone(&accepting);
                    let _ = std::thread::Builder::new()
                        .name("soak-cut-tunnel".to_string())
                        .spawn(move || serve(client, &shared, allowed));
                }
            })?;
        Ok(Self { address, shared })
    }

    /// The value of `HTTPS_PROXY` for the daemon.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Refuses every new tunnel and closes the open ones.
    pub fn cut(&self) {
        self.shared.cut.store(true, Ordering::SeqCst);
        let tunnels = std::mem::take(&mut *self.shared.tunnels.lock().unwrap());
        for ends in tunnels.values() {
            for end in ends {
                let _ = end.shutdown(Shutdown::Both);
            }
        }
    }

    pub fn restore(&self) {
        self.shared.cut.store(false, Ordering::SeqCst);
    }

    /// The tunnels that the proxy opened, and those that it refused
    /// because the route was cut, since it started.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.shared.opened.load(Ordering::SeqCst),
            self.shared.refused.load(Ordering::SeqCst),
        )
    }
}

impl Drop for CutProxy {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.cut();
        // Wakes the thread that accepts, which then sees the stop.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
    }
}

/// The host and the port of a `CONNECT` request, from its head.
fn connect_target(head: &str) -> Option<(&str, u16)> {
    let line = head.lines().next()?;
    let mut words = line.split_whitespace();
    if words.next()? != "CONNECT" {
        return None;
    }
    let (host, port) = words.next()?.rsplit_once(':')?;
    Some((host, port.parse().ok()?))
}

fn answer(client: &mut TcpStream, status: &str) {
    let _ = client.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").as_bytes());
    let _ = client.shutdown(Shutdown::Both);
}

fn serve(mut client: TcpStream, shared: &Shared, allowed: fn(&str, u16) -> bool) {
    let _ = client.set_read_timeout(Some(WAIT));
    let mut head = Vec::new();
    let mut buffer = [0u8; 1024];
    let end = loop {
        match client.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => head.extend_from_slice(&buffer[..read]),
        }
        if let Some(at) = head.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
        if head.len() > MAX_HEAD {
            return answer(&mut client, "431 Request Header Fields Too Large");
        }
    };
    let text = String::from_utf8_lossy(&head[..end]).into_owned();
    let Some((host, port)) = connect_target(&text) else {
        return answer(&mut client, "405 Method Not Allowed");
    };
    if !allowed(host, port) {
        return answer(&mut client, "403 Forbidden");
    }
    if shared.cut.load(Ordering::SeqCst) {
        shared.refused.fetch_add(1, Ordering::SeqCst);
        return answer(&mut client, "503 Service Unavailable");
    }
    let upstream = (host, port).to_socket_addrs().ok().and_then(|addresses| {
        addresses
            .into_iter()
            .find_map(|address| TcpStream::connect_timeout(&address, WAIT).ok())
    });
    let Some(mut upstream) = upstream else {
        return answer(&mut client, "502 Bad Gateway");
    };
    let _ = client.set_read_timeout(None);
    let id = shared.next_tunnel.fetch_add(1, Ordering::SeqCst);
    {
        let mut tunnels = shared.tunnels.lock().unwrap();
        // A cut that came while the proxy connected closes this tunnel
        // as well: it is never registered.
        if shared.cut.load(Ordering::SeqCst) {
            shared.refused.fetch_add(1, Ordering::SeqCst);
            return answer(&mut client, "503 Service Unavailable");
        }
        let (Ok(client_end), Ok(upstream_end)) = (client.try_clone(), upstream.try_clone()) else {
            return answer(&mut client, "502 Bad Gateway");
        };
        tunnels.insert(id, [client_end, upstream_end]);
    }
    shared.opened.fetch_add(1, Ordering::SeqCst);
    let carried = client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_ok()
        && upstream.write_all(&head[end..]).is_ok();
    if carried
        && let (Ok(mut from_client), Ok(mut to_client)) = (client.try_clone(), upstream.try_clone())
    {
        let mut to_upstream = upstream;
        let up = std::thread::Builder::new()
            .name("soak-cut-tunnel-up".to_string())
            .spawn(move || {
                let _ = std::io::copy(&mut from_client, &mut to_upstream);
                let _ = to_upstream.shutdown(Shutdown::Write);
            });
        let _ = std::io::copy(&mut to_client, &mut client);
        let _ = client.shutdown(Shutdown::Write);
        if let Ok(up) = up {
            let _ = up.join();
        }
    }
    if let Some(ends) = shared.tunnels.lock().unwrap().remove(&id) {
        for end in ends {
            let _ = end.shutdown(Shutdown::Both);
        }
    }
}

/// HTTPS to a host of the Google APIs, the one place that the daemon of
/// a run on Google Drive talks to.
pub fn is_google_api(host: &str, port: u16) -> bool {
    port == 443 && (host == "googleapis.com" || host.ends_with(".googleapis.com"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server on loopback that sends back what it reads.
    fn echo_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut reader = stream.try_clone().unwrap();
                    let mut writer = stream;
                    let _ = std::io::copy(&mut reader, &mut writer);
                });
            }
        });
        address
    }

    fn any_loopback(host: &str, _port: u16) -> bool {
        host == "127.0.0.1"
    }

    /// Opens a tunnel to `target` and returns the stream with the
    /// status line of the answer.
    fn open(proxy: &CutProxy, target: SocketAddr) -> (TcpStream, String) {
        let mut stream = TcpStream::connect(proxy.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let status = String::from_utf8_lossy(&head)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        (stream, status)
    }

    fn echoes(stream: &mut TcpStream) -> bool {
        if stream.write_all(b"ping").is_err() {
            return false;
        }
        let mut answer = [0u8; 4];
        stream.read_exact(&mut answer).is_ok() && &answer == b"ping"
    }

    #[test]
    fn a_cut_closes_the_open_tunnels_and_refuses_new_ones_until_the_route_is_back() {
        let target = echo_server();
        let proxy = CutProxy::start(any_loopback).unwrap();

        let (mut before, status) = open(&proxy, target);
        assert!(status.contains(" 200 "), "{status}");
        assert!(echoes(&mut before));

        proxy.cut();
        assert!(!echoes(&mut before), "a cut closes a tunnel that was open");
        let (_, status) = open(&proxy, target);
        assert!(status.contains(" 503 "), "{status}");

        proxy.restore();
        let (mut after, status) = open(&proxy, target);
        assert!(status.contains(" 200 "), "{status}");
        assert!(echoes(&mut after));
        assert_eq!(proxy.counts(), (2, 1));
    }

    #[test]
    fn the_proxy_carries_only_tunnels_to_the_hosts_it_allows() {
        let target = echo_server();
        let proxy = CutProxy::start(|_, _| false).unwrap();
        let (_, status) = open(&proxy, target);
        assert!(status.contains(" 403 "), "{status}");

        let mut plain = TcpStream::connect(proxy.address).unwrap();
        plain
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        plain
            .write_all(b"GET http://127.0.0.1/ HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut answer = String::new();
        let _ = plain.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 405 "), "{answer}");
    }

    #[test]
    fn only_the_hosts_of_the_google_apis_are_allowed() {
        assert!(is_google_api("www.googleapis.com", 443));
        assert!(is_google_api("oauth2.googleapis.com", 443));
        assert!(!is_google_api("www.googleapis.com", 80));
        assert!(!is_google_api("googleapis.com.example", 443));
        assert!(!is_google_api("evilgoogleapis.com", 443));
    }
}
