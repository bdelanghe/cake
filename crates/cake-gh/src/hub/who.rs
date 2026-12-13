//! Who: names the caller of each request.
//!
//! On the unix socket the kernel says who connected: the peer's pid (`LOCAL_PEEREPID` on macOS,
//! `SO_PEERCRED` on Linux, through tokio's `peer_cred`), and the hub reads that process's name.
//! On TCP there is no pid to trust, so the caller names itself with an `X-Cake-Caller` header,
//! else it is its peer address. The header is stripped here, so GitHub never sees it. The
//! User-Agent is kept (gh's says `Agent/claude-code_…` when an agent is calling), and forwarded
//! as it came.
//!
//! Who also says what kind of caller it is, for the Budget layer: a key run, or background. On
//! the socket a caller is a key run when it or an ancestor holds a key-run lease ([`super::lease`]);
//! on TCP when it sends `X-Cake-Caller-Kind: key-run`. That header is never believed on the
//! socket, where the kernel names the caller, and it is stripped too. Everything else is
//! background.
//!
//! Before any of that, [`admit`] says whether a request may come in at all: on TCP only with the
//! hub's key and a Host of this machine, and from no browser on either listener. So a TCP
//! caller's `X-Cake-Caller-Kind` is read only from one that sent the hub's key.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::{Context, Poll};

use http::header::{HOST, ORIGIN, USER_AGENT};
use http::{HeaderMap, Request, StatusCode};
use serde::Serialize;
use tower_layer::Layer;
use tower_service::Service;

use super::forward::is_local;
use super::lease;
use crate::reserve::Caller as Kind;

/// The header a TCP caller names itself with. Stripped before anything is forwarded.
pub const CALLER_HEADER: &str = "x-cake-caller";

/// The header a TCP caller says it is a key run with (`key-run`). Believed on TCP only; stripped
/// on both listeners.
pub const KIND_HEADER: &str = "x-cake-caller-kind";

/// The header a TCP caller sends the hub's key in: the contents of the key file the hub writes
/// at start. Taken off every request on either listener; never forwarded.
pub const KEY_HEADER: &str = "x-cake-hub-key";

/// Whether `a` and `b` are the same bytes, in a time that does not depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Whether a request may come in at all, before any layer reads it; else the status and a plain
/// sentence why. On either listener a request a browser sent (it carries `Origin` or
/// `Sec-Fetch-Site`) is refused. On TCP the Host must name this machine ([`is_local`]; any other
/// name is a DNS rebinding) and `sent` must be the hub's `key`. The socket needs no key: only
/// this user can open it.
pub fn admit(
    peer: &Peer,
    headers: &HeaderMap,
    sent: Option<&[u8]>,
    key: Option<&[u8]>,
) -> Result<(), (StatusCode, String)> {
    if headers.contains_key(ORIGIN) || headers.contains_key("sec-fetch-site") {
        let why = "cake hub: a request from a browser (it sends Origin or Sec-Fetch-Site) is refused\n";
        return Err((StatusCode::FORBIDDEN, why.into()));
    }
    if let Peer::Socket { .. } = peer {
        return Ok(());
    }
    let host = headers.get(HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !is_local(host) {
        let why = format!(
            "cake hub: Host {host:?} is not this machine; on TCP the hub answers to localhost, 127.0.0.1, [::1], github.localhost and gh-passthrough.localhost\n"
        );
        return Err((StatusCode::MISDIRECTED_REQUEST, why));
    }
    match (sent, key) {
        (Some(s), Some(k)) if same(s, k) => Ok(()),
        (None, _) => {
            let why = "cake hub: no X-Cake-Hub-Key; on TCP send the key from the hub's key file\n";
            Err((StatusCode::FORBIDDEN, why.into()))
        }
        _ => Err((StatusCode::FORBIDDEN, "cake hub: that X-Cake-Hub-Key is not this hub's\n".into())),
    }
}

/// The longest caller name kept from the header.
const NAME_MAX: usize = 80;

/// Where a request came in, as the listener knows it: put on each request's extensions by the
/// connection that read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Peer {
    /// the unix socket; `pid` is the connecting process, when the kernel says it
    Socket { pid: Option<i32> },
    /// loopback TCP
    Tcp(SocketAddr),
}

/// Who is spending: what Who puts on each request's extensions, and what Spend logs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Caller {
    /// the name totals group by: the process name on the socket (else `pid N`), the
    /// `X-Cake-Caller` header on TCP (else the peer's IP address)
    #[serde(rename = "caller")]
    pub label: String,
    pub pid: Option<i32>,
    /// the socket peer's process name, as the kernel gives it
    pub process: Option<String>,
    /// the TCP peer's address
    pub peer: Option<String>,
    /// the request's User-Agent
    pub agent: Option<String>,
    /// `key-run` or `background`, for the reserve
    pub kind: Kind,
}

/// A header value as a name: trimmed, control characters dropped, at most [`NAME_MAX`]
/// characters; nothing when that leaves nothing.
fn clean(s: &str) -> Option<String> {
    let s: String = s.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
    (!s.is_empty()).then_some(s)
}

/// Name the caller of one request. `process_name` reads a pid's process name (the real one is
/// [`process_name`]; tests pass their own).
pub fn name(
    peer: Option<&Peer>,
    header: Option<&str>,
    agent: Option<&str>,
    process_name: impl Fn(i32) -> Option<String>,
) -> Caller {
    let agent = agent.and_then(clean);
    match peer {
        Some(Peer::Socket { pid: Some(pid) }) => {
            let process = process_name(*pid);
            Caller {
                label: process.clone().unwrap_or_else(|| format!("pid {pid}")),
                pid: Some(*pid),
                process,
                agent,
                ..Caller::default()
            }
        }
        Some(Peer::Socket { pid: None }) => Caller {
            label: "socket".into(),
            agent,
            ..Caller::default()
        },
        Some(Peer::Tcp(addr)) => Caller {
            label: header.and_then(clean).unwrap_or_else(|| addr.ip().to_string()),
            peer: Some(addr.to_string()),
            agent,
            ..Caller::default()
        },
        None => Caller {
            label: "unknown".into(),
            agent,
            ..Caller::default()
        },
    }
}

/// The name of process `pid`: `/proc/<pid>/comm` on Linux.
#[cfg(target_os = "linux")]
pub fn process_name(pid: i32) -> Option<String> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    clean(&s)
}

/// The name of process `pid`: libproc's `proc_name` on macOS.
#[cfg(target_os = "macos")]
pub fn process_name(pid: i32) -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: proc_name writes at most `buf.len()` bytes into `buf` and returns how many it wrote
    // (0 or less when the pid is gone or not ours to read).
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    clean(&String::from_utf8_lossy(&buf[..(n as usize).min(buf.len())]))
}

/// No way to read a process name here.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_name(_pid: i32) -> Option<String> {
    None
}

/// The kind of one request's caller: a key run when a TCP caller says `key-run` in
/// [`KIND_HEADER`], or when a socket caller (or an ancestor) holds a lease in `leases`;
/// background otherwise, and always when there is no lease directory and no TCP header.
pub fn kind(peer: Option<&Peer>, header: Option<&str>, leases: Option<&Path>) -> Kind {
    match peer {
        Some(Peer::Tcp(_)) if header.is_some_and(|h| h.trim().eq_ignore_ascii_case("key-run")) => {
            Kind::KeyRun
        }
        Some(Peer::Socket { pid: Some(pid) }) if leases.is_some_and(|d| lease::held(d, *pid)) => {
            Kind::KeyRun
        }
        _ => Kind::Background,
    }
}

/// The Who layer: puts a [`Caller`] on each request and strips `X-Cake-Caller` and
/// `X-Cake-Caller-Kind`. `leases` is the key-run lease directory; none makes every socket
/// caller background.
#[derive(Debug, Clone, Default)]
pub struct WhoLayer {
    leases: Option<Arc<PathBuf>>,
}

impl WhoLayer {
    pub fn new(leases: Option<PathBuf>) -> Self {
        WhoLayer {
            leases: leases.map(Arc::new),
        }
    }
}

impl<S> Layer<S> for WhoLayer {
    type Service = Who<S>;

    fn layer(&self, inner: S) -> Who<S> {
        Who {
            inner,
            leases: self.leases.clone(),
        }
    }
}

/// See [`WhoLayer`]. Any body type: Who reads only the head.
#[derive(Debug, Clone)]
pub struct Who<S> {
    inner: S,
    leases: Option<Arc<PathBuf>>,
}

impl<S, B> Service<Request<B>> for Who<S>
where
    S: Service<Request<B>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<B>) -> S::Future {
        // `remove` takes every value of the header and returns the first
        let header = req.headers_mut().remove(CALLER_HEADER);
        let kind_header = req.headers_mut().remove(KIND_HEADER);
        let mut caller = name(
            req.extensions().get::<Peer>(),
            header.as_ref().and_then(|v| v.to_str().ok()),
            req.headers().get(USER_AGENT).and_then(|v| v.to_str().ok()),
            process_name,
        );
        caller.kind = kind(
            req.extensions().get::<Peer>(),
            kind_header.as_ref().and_then(|v| v.to_str().ok()),
            self.leases.as_deref().map(PathBuf::as_path),
        );
        req.extensions_mut().insert(caller);
        self.inner.call(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gh(_: i32) -> Option<String> {
        Some("gh".into())
    }

    #[test]
    fn a_socket_caller_is_its_process_name_and_pid() {
        let c = name(
            Some(&Peer::Socket { pid: Some(4242) }),
            Some("ignored on the socket"),
            Some("GitHub CLI 2.98.0 Agent/claude-code_x_agent"),
            gh,
        );
        assert_eq!(c.label, "gh");
        assert_eq!(c.pid, Some(4242));
        assert_eq!(c.process.as_deref(), Some("gh"));
        assert_eq!(c.agent.as_deref(), Some("GitHub CLI 2.98.0 Agent/claude-code_x_agent"));
    }

    #[test]
    fn a_socket_caller_whose_name_cannot_be_read_is_its_pid() {
        let c = name(Some(&Peer::Socket { pid: Some(7) }), None, None, |_| None);
        assert_eq!((c.label.as_str(), c.pid, c.process), ("pid 7", Some(7), None));
        let c = name(Some(&Peer::Socket { pid: None }), None, None, gh);
        assert_eq!(c.label, "socket");
    }

    #[test]
    fn a_tcp_caller_is_its_header_else_its_address() {
        let addr: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        let c = name(Some(&Peer::Tcp(addr)), Some("  fleet-watch\r\n"), None, gh);
        assert_eq!(c.label, "fleet-watch");
        assert_eq!(c.peer.as_deref(), Some("127.0.0.1:5555"));
        assert_eq!(c.pid, None);
        let c = name(Some(&Peer::Tcp(addr)), Some("   "), None, gh);
        assert_eq!(c.label, "127.0.0.1");
        let c = name(Some(&Peer::Tcp(addr)), Some("x".repeat(200).as_str()), None, gh);
        assert_eq!(c.label.len(), NAME_MAX);
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn tcp_needs_the_key_and_a_host_of_this_machine_and_no_browser_gets_in() {
        let tcp = Peer::Tcp("127.0.0.1:5555".parse().unwrap());
        let sock = Peer::Socket { pid: Some(1) };
        let key = Some(&b"k3y"[..]);
        let local = headers(&[("host", "127.0.0.1:8787")]);
        assert_eq!(admit(&tcp, &local, key, key), Ok(()));
        for host in [
            "localhost:8787",
            "[::1]:8787",
            "GitHub.localhost",
            "github.localhost:443",
            "gh-passthrough.localhost:8180",
        ] {
            assert_eq!(admit(&tcp, &headers(&[("host", host)]), key, key), Ok(()), "{host}");
        }
        let status = |r: Result<(), (StatusCode, String)>| r.unwrap_err().0;
        assert_eq!(status(admit(&tcp, &local, None, key)), StatusCode::FORBIDDEN, "no key");
        assert_eq!(status(admit(&tcp, &local, Some(&b"k3x"[..]), key)), StatusCode::FORBIDDEN, "another key");
        assert_eq!(status(admit(&tcp, &local, Some(&b"k3y!"[..]), key)), StatusCode::FORBIDDEN, "longer");
        assert_eq!(status(admit(&tcp, &local, key, None)), StatusCode::FORBIDDEN, "no key kept");
        for host in ["evil.example:8787", "api.github.com", "127.0.0.1.evil.example", "localhost.evil"] {
            let (s, why) = admit(&tcp, &headers(&[("host", host)]), key, key).unwrap_err();
            assert_eq!(s, StatusCode::MISDIRECTED_REQUEST, "{host}");
            assert!(why.contains(host), "the refusal names the host: {why}");
        }
        assert_eq!(status(admit(&tcp, &HeaderMap::new(), key, key)), StatusCode::MISDIRECTED_REQUEST);
        for browser in [("origin", "https://evil.example"), ("sec-fetch-site", "cross-site")] {
            let h = headers(&[("host", "127.0.0.1:8787"), browser]);
            assert_eq!(status(admit(&tcp, &h, key, key)), StatusCode::FORBIDDEN, "{browser:?}");
            assert_eq!(status(admit(&sock, &h, None, None)), StatusCode::FORBIDDEN, "{browser:?} on the socket");
        }
        // the socket: no key, and gh's own Host
        assert_eq!(admit(&sock, &headers(&[("host", "api.github.com")]), None, None), Ok(()));
    }

    #[test]
    fn same_compares_every_byte() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"ab"));
        assert!(same(b"", b""));
    }

    #[test]
    fn a_key_run_is_a_tcp_caller_that_says_so_or_a_socket_caller_with_a_lease() {
        let addr: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        let tcp = Peer::Tcp(addr);
        assert_eq!(kind(Some(&tcp), Some(" Key-Run "), None), Kind::KeyRun);
        assert_eq!(kind(Some(&tcp), Some("background"), None), Kind::Background);
        assert_eq!(kind(Some(&tcp), None, None), Kind::Background);

        let me = Peer::Socket {
            pid: Some(std::process::id() as i32),
        };
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(kind(Some(&me), Some("key-run"), Some(dir.path())), Kind::Background, "never on the socket");
        let _lease = lease::hold(dir.path()).unwrap();
        assert_eq!(kind(Some(&me), None, Some(dir.path())), Kind::KeyRun);
        assert_eq!(kind(Some(&me), None, None), Kind::Background, "no lease directory");
        assert_eq!(kind(Some(&Peer::Socket { pid: None }), None, Some(dir.path())), Kind::Background);
        assert_eq!(kind(None, Some("key-run"), Some(dir.path())), Kind::Background);
    }

    #[test]
    fn a_request_from_no_known_listener_is_unknown() {
        assert_eq!(name(None, Some("x"), None, gh).label, "unknown");
    }

    #[test]
    fn this_process_has_a_name() {
        // the real lookup, on this test's own pid (Linux and macOS)
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            let n = process_name(std::process::id() as i32);
            assert!(n.as_deref().is_some_and(|n| !n.is_empty()), "{n:?}");
        }
    }
}
