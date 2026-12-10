//! `cake hub proxy` end to end: the hub on a temp unix socket and a loopback port, in front of a
//! fake plain-http GitHub, driven with raw HTTP/1.1 the way gh sends it over `http_unix_socket`.
#![cfg(feature = "hub")]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cake_gh::hub::{Hub, Options};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};

const HUB_TOKEN: &str = "hub-token-1234";
const CALLER_TOKEN: &str = "caller-token-5678";
const AGENT: &str = "GitHub CLI 2.98.0 Agent/claude-code_test_agent";

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// One whole HTTP/1.1 request off `s`: the head, and a body by Content-Length or chunked.
async fn read_request<S: AsyncRead + Unpin>(s: &mut S) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let start = end + 4;
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok());
            let done = match len {
                Some(n) => buf.len() >= start + n,
                None if head.contains("transfer-encoding: chunked") => find(&buf[start..], b"0\r\n\r\n").is_some(),
                None => true,
            };
            if done {
                return String::from_utf8_lossy(&buf).into_owned();
            }
        }
        let n = s.read(&mut chunk).await.unwrap();
        if n == 0 {
            return String::from_utf8_lossy(&buf).into_owned();
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// A fake GitHub on loopback, plain http: answers every request with GitHub's rate-limit
/// headers (`graphql` for `POST /graphql`, `core` otherwise), 404 under `/missing`, and keeps
/// each request it saw, whole.
async fn fake_github() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let kept = kept.clone();
            tokio::spawn(async move {
                let req = read_request(&mut s).await;
                let (status, resource, body) = if req.starts_with("POST /graphql ") {
                    ("200 OK", "graphql", r#"{"data":{"viewer":{"login":"octocat"}}}"#)
                } else if req.starts_with("GET /missing") {
                    ("404 Not Found", "core", r#"{"message":"Not Found"}"#)
                } else {
                    ("200 OK", "core", r#"{"login":"octocat"}"#)
                };
                kept.lock().unwrap().push(req);
                let res = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-RateLimit-Limit: 5000\r\nX-RateLimit-Remaining: 4321\r\nX-RateLimit-Used: 679\r\nX-RateLimit-Reset: 1797002411\r\nX-RateLimit-Resource: {resource}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(res.as_bytes()).await.unwrap();
                let _ = s.shutdown().await;
            });
        }
    });
    (addr, seen)
}

struct Running {
    socket: PathBuf,
    tcp: SocketAddr,
    log: PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

/// A hub on a temp socket and a free loopback port, in front of a fresh fake GitHub.
async fn start() -> Running {
    let (upstream, seen) = fake_github().await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("hub/github.sock");
    let log = dir.path().join("hub/spend.jsonl");
    let hub = Hub::bind(Options {
        socket: Some(socket.clone()),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        upstream: format!("http://{upstream}"),
        token: Some(HUB_TOKEN.into()),
        log: Some(log.clone()),
    })
    .await
    .unwrap();
    let tcp = hub.tcp_addr().unwrap();
    tokio::spawn(hub.run());
    Running {
        socket,
        tcp,
        log,
        seen,
        _dir: dir,
    }
}

/// One request the way gh sends it (`Connection: close`, its own token), plus `extra` headers;
/// returns the status, the head (lowercased) and the body.
async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    mut s: S,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: api.github.com\r\nAuthorization: token {CALLER_TOKEN}\r\nUser-Agent: {AGENT}\r\nX-Github-Api-Version: 2022-11-28\r\nAccept: application/vnd.github+json\r\nConnection: close\r\n"
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_ascii_lowercase(), body.to_string())
}

async fn on_socket(p: &Path, method: &str, path: &str, extra: &[(&str, &str)], body: &str) -> (u16, String, String) {
    send(UnixStream::connect(p).await.unwrap(), method, path, extra, body).await
}

async fn on_tcp(a: SocketAddr, method: &str, path: &str, extra: &[(&str, &str)], body: &str) -> (u16, String, String) {
    send(TcpStream::connect(a).await.unwrap(), method, path, extra, body).await
}

fn lines(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn a_socket_call_reaches_github_under_the_hubs_token_and_is_logged() {
    let hub = start().await;
    let (status, head, body) = on_socket(
        &hub.socket,
        "GET",
        "/repos/o/r/pulls/7?state=open&per_page=100",
        &[("X-Cake-Caller", "not-on-the-socket")],
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, r#"{"login":"octocat"}"#);
    assert!(head.contains("x-ratelimit-remaining: 4321"), "{head}");

    // what GitHub saw: the hub's token and not the caller's, the caller's own headers kept,
    // the caller header gone, the query string passed on
    let seen = hub.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let up = seen[0].to_ascii_lowercase();
    assert!(up.starts_with("get /repos/o/r/pulls/7?state=open&per_page=100 http/1.1\r\n"), "{up}");
    assert!(up.contains(&format!("\r\nauthorization: token {HUB_TOKEN}\r\n")), "{up}");
    assert!(!up.contains(CALLER_TOKEN), "{up}");
    assert!(!up.contains("x-cake-caller"), "{up}");
    assert!(up.contains(&format!("\r\nuser-agent: {}\r\n", AGENT.to_ascii_lowercase())), "{up}");
    assert!(up.contains("\r\nx-github-api-version: 2022-11-28\r\n"), "{up}");
    assert!(!up.contains("api.github.com"), "the Host is the upstream's: {up}");

    // one line, naming this test's own process (the socket's peer) and what was spent
    let logged = lines(&hub.log);
    assert_eq!(logged.len(), 1);
    let l = &logged[0];
    assert_eq!(l["pid"], std::process::id());
    let expect = l["process"]
        .as_str()
        .map_or(format!("pid {}", std::process::id()), str::to_string);
    assert_eq!(l["caller"], expect.as_str());
    assert_eq!(l["agent"], AGENT);
    assert_eq!(l["method"], "GET");
    assert_eq!(l["path"], "/repos/o/r/pulls/7", "no query in the log");
    assert_eq!(l["status"], 200);
    assert_eq!(l["resource"], "core");
    assert_eq!(l["limit"], 5000);
    assert_eq!(l["remaining"], 4321);
    assert_eq!(l["used"], 679);
    assert_eq!(l["reset"], 1_797_002_411u64);
    let text = std::fs::read_to_string(&hub.log).unwrap();
    assert!(!text.contains(HUB_TOKEN) && !text.contains(CALLER_TOKEN), "{text}");
}

#[tokio::test]
async fn a_tcp_caller_is_named_by_its_header_which_github_never_sees() {
    let hub = start().await;
    let query = r#"{"query":"query PullsAndChecks { viewer { login } }","variables":{}}"#;
    let (status, _, body) = on_tcp(hub.tcp, "POST", "/graphql", &[("X-Cake-Caller", "fleet-watch")], query).await;
    assert_eq!(status, 200);
    assert_eq!(body, r#"{"data":{"viewer":{"login":"octocat"}}}"#);

    let seen = hub.seen.lock().unwrap().clone();
    let up = seen[0].to_ascii_lowercase();
    assert!(!up.contains("x-cake-caller") && !up.contains("fleet-watch"), "{up}");
    assert!(up.contains(&format!("\r\nauthorization: token {HUB_TOKEN}\r\n")), "{up}");
    assert!(seen[0].ends_with(query), "the body went on as it came: {}", seen[0]);

    let logged = lines(&hub.log);
    let l = &logged[0];
    assert_eq!(l["caller"], "fleet-watch");
    assert_eq!(l["pid"], Value::Null);
    assert!(l["peer"].as_str().unwrap().starts_with("127.0.0.1:"), "{l}");
    assert_eq!(l["op"], "PullsAndChecks");
    assert_eq!(l["resource"], "graphql");

    // without the header, the caller is its address
    let (status, _, body) = on_tcp(hub.tcp, "GET", "/missing/thing", &[], "").await;
    assert_eq!(status, 404, "GitHub's status comes back as it was");
    assert_eq!(body, r#"{"message":"Not Found"}"#);
    let logged = lines(&hub.log);
    let l = &logged[1];
    assert_eq!(l["caller"], "127.0.0.1");
    assert_eq!(l["status"], 404);
}

#[tokio::test]
async fn spend_totals_the_last_hour_and_is_never_forwarded() {
    let hub = start().await;
    on_tcp(hub.tcp, "GET", "/user", &[("X-Cake-Caller", "fleet-watch")], "").await;
    on_tcp(hub.tcp, "GET", "/user", &[("X-Cake-Caller", "fleet-watch")], "").await;
    let q = r#"{"query":"{ viewer { login } }"}"#;
    on_tcp(hub.tcp, "POST", "/graphql", &[("X-Cake-Caller", "chitin-changelist")], q).await;
    on_socket(&hub.socket, "GET", "/user", &[], "").await;
    assert_eq!(hub.seen.lock().unwrap().len(), 4);

    for (status, head, body) in [
        on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await,
        on_socket(&hub.socket, "GET", "/_cake/spend", &[], "").await,
    ] {
        assert_eq!(status, 200);
        assert!(head.contains("content-type: application/json"), "{head}");
        let t: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(t["calls"], 4, "{t}");
        assert_eq!(t["callers"]["fleet-watch"]["calls"], 2, "{t}");
        assert_eq!(t["callers"]["fleet-watch"]["resources"]["core"], 2, "{t}");
        assert_eq!(t["callers"]["chitin-changelist"]["resources"]["graphql"], 1, "{t}");
        assert_eq!(t["resources"]["core"]["calls"], 3, "{t}");
        assert_eq!(t["resources"]["core"]["remaining"], 4321, "{t}");
        assert_eq!(t["resources"]["graphql"]["calls"], 1, "{t}");
    }
    assert_eq!(hub.seen.lock().unwrap().len(), 4, "/_cake/spend never reached GitHub");
    assert_eq!(lines(&hub.log).len(), 4, "/_cake/spend is not a call");
}

#[tokio::test]
async fn an_upstream_that_cannot_be_reached_is_a_502_and_still_logged() {
    // a port that was just free: nothing listens there
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("spend.jsonl");
    let hub = Hub::bind(Options {
        socket: None,
        listen: Some("127.0.0.1:0".parse().unwrap()),
        upstream: format!("http://{free}"),
        token: Some(HUB_TOKEN.into()),
        log: Some(log.clone()),
    })
    .await
    .unwrap();
    let tcp = hub.tcp_addr().unwrap();
    tokio::spawn(hub.run());
    let (status, _, body) = on_tcp(tcp, "GET", "/user", &[], "").await;
    assert_eq!(status, 502);
    assert!(body.starts_with("cake hub: the upstream could not be reached"), "{body}");
    assert!(!body.contains(HUB_TOKEN), "{body}");
    assert_eq!(lines(&log)[0]["status"], 502);
}

#[tokio::test]
async fn the_hub_refuses_a_listener_off_this_machine_and_a_live_socket() {
    let dir = tempfile::tempdir().unwrap();
    let opts = |socket: Option<PathBuf>, listen: &str| Options {
        socket,
        listen: Some(listen.parse().unwrap()),
        upstream: "http://127.0.0.1:9".into(),
        token: None,
        log: None,
    };
    let e = Hub::bind(opts(None, "0.0.0.0:0")).await.err().unwrap();
    assert!(format!("{e}").contains("not a loopback address"), "{e}");

    let socket = dir.path().join("github.sock");
    let first = Hub::bind(opts(Some(socket.clone()), "127.0.0.1:0")).await.unwrap();
    let e = Hub::bind(opts(Some(socket.clone()), "127.0.0.1:0")).await.err().unwrap();
    assert!(format!("{e}").contains("already served"), "{e}");
    drop(first);
    // the hub that bound it is gone: its socket file is replaced
    Hub::bind(opts(Some(socket), "127.0.0.1:0")).await.unwrap();
}
