//! `cake hub proxy` end to end: the hub on a temp unix socket and a loopback port, in front of a
//! fake plain-http GitHub, driven with raw HTTP/1.1 the way gh sends it over `http_unix_socket`.
#![cfg(feature = "hub")]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cake_gh::hub::{CacheOptions, Hub, LOOP_LIMIT, Options, lease, now};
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

/// `data` as gzip, as GitHub sends it to a request that accepts gzip: one stored (uncompressed)
/// deflate block, which every gzip reader takes. At most 64 KiB.
fn gzip(data: &[u8]) -> Vec<u8> {
    let crc = !data.iter().fold(!0u32, |mut c, &b| {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
        c
    });
    let len = u16::try_from(data.len()).unwrap();
    // magic, deflate, no flags, no time, no extra flags, unknown OS
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    // the final block, stored
    out.push(1);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// What the fake GitHub says is left of each pool, as (remaining, reset), out of 5000: 4321
/// left, resetting at 1797002411, unless a test sets it.
#[derive(Clone, Default)]
struct Rates(Arc<Mutex<HashMap<&'static str, (u64, u64)>>>);

impl Rates {
    fn set(&self, resource: &'static str, remaining: u64, reset: u64) {
        self.0.lock().unwrap().insert(resource, (remaining, reset));
    }

    fn get(&self, resource: &str) -> (u64, u64) {
        self.0.lock().unwrap().get(resource).copied().unwrap_or((4321, 1_797_002_411))
    }
}

/// A fake GitHub on loopback, plain http: answers every request with GitHub's rate-limit
/// headers from `Rates` (`graphql` for `POST /graphql`, `core` otherwise), 404 under
/// `/missing`, ETag `"v1"` under `/cached/` (and a 304 to `If-None-Match: "v1"` there),
/// `GET /rate_limit` with the `core` and `graphql` pools in its body and no
/// rate-limit headers, and keeps each request it saw, whole.
async fn fake_github() -> (SocketAddr, Arc<Mutex<Vec<String>>>, Rates) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rates = Rates::default();
    let kept = seen.clone();
    let left = rates.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let kept = kept.clone();
            let left = left.clone();
            tokio::spawn(async move {
                let req = read_request(&mut s).await;
                let pool = |name: &str| {
                    let (remaining, reset) = left.get(name);
                    format!(r#"{{"limit":5000,"used":{},"remaining":{remaining},"reset":{reset}}}"#, 5000 - remaining)
                };
                let (status, resource, body) = if req.starts_with("POST /graphql ") {
                    ("200 OK", Some("graphql"), r#"{"data":{"viewer":{"login":"octocat"}}}"#.to_string())
                } else if req.starts_with("GET /rate_limit ") {
                    let body = format!(r#"{{"resources":{{"core":{},"graphql":{}}}}}"#, pool("core"), pool("graphql"));
                    ("200 OK", None, body)
                } else if req.starts_with("GET /missing") {
                    ("404 Not Found", Some("core"), r#"{"message":"Not Found"}"#.to_string())
                } else if req.starts_with("GET /cached/") && req.to_ascii_lowercase().contains("\r\nif-none-match: \"v1\"\r\n") {
                    ("304 Not Modified", Some("core"), String::new())
                } else {
                    ("200 OK", Some("core"), r#"{"login":"octocat"}"#.to_string())
                };
                let headers = match resource {
                    Some(r) => {
                        let (remaining, reset) = left.get(r);
                        format!(
                            "X-RateLimit-Limit: 5000\r\nX-RateLimit-Remaining: {remaining}\r\nX-RateLimit-Used: {}\r\nX-RateLimit-Reset: {reset}\r\nX-RateLimit-Resource: {r}\r\n",
                            5000 - remaining
                        )
                    }
                    None => String::new(),
                };
                // under /cached/, every answer has an ETag
                let etag = if req.starts_with("GET /cached/") { "ETag: \"v1\"\r\n" } else { "" };
                // GraphQL answers vary as GitHub's do, and come gzipped when the request accepts it
                let graphql = req.starts_with("POST /graphql ");
                let vary = if graphql { "Vary: Accept, Accept-Encoding, X-Requested-With\r\n" } else { "" };
                let gzipped = graphql && req.to_ascii_lowercase().contains("\r\naccept-encoding: gzip");
                kept.lock().unwrap().push(req);
                let (body, encoding) = if gzipped {
                    (gzip(body.as_bytes()), "Content-Encoding: gzip\r\n")
                } else {
                    (body.into_bytes(), "")
                };
                let mut res = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}{etag}{vary}{encoding}Connection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                res.extend_from_slice(&body);
                s.write_all(&res).await.unwrap();
                let _ = s.shutdown().await;
            });
        }
    });
    (addr, seen, rates)
}

struct Running {
    socket: PathBuf,
    tcp: SocketAddr,
    log: PathBuf,
    leases: PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    rates: Rates,
    _dir: tempfile::TempDir,
}

impl Running {
    fn sent(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

/// A hub on a temp socket and a free loopback port, in front of a fresh fake GitHub.
async fn start() -> Running {
    start_with(LOOP_LIMIT, None).await
}

/// [`start`], with this loop limit and `--on-reserve` command.
async fn start_with(loop_limit: usize, on_reserve: Option<Vec<String>>) -> Running {
    let (upstream, seen, rates) = fake_github().await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("hub/github.sock");
    let log = dir.path().join("hub/spend.jsonl");
    let leases = dir.path().join("hub/key-runs");
    let hub = Hub::bind(Options {
        socket: Some(socket.clone()),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        upstream: format!("http://{upstream}"),
        token: Some(HUB_TOKEN.into()),
        log: Some(log.clone()),
        leases: Some(leases.clone()),
        loop_limit,
        on_reserve,
        cache: CacheOptions::default(),
    })
    .await
    .unwrap();
    let tcp = hub.tcp_addr().unwrap();
    tokio::spawn(hub.run());
    Running {
        socket,
        tcp,
        log,
        leases,
        seen,
        rates,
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
    // lossy: a gzipped body is not text
    let text = String::from_utf8_lossy(&raw).into_owned();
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
        leases: None,
        loop_limit: LOOP_LIMIT,
        on_reserve: None,
        cache: CacheOptions::default(),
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
        leases: None,
        loop_limit: LOOP_LIMIT,
        on_reserve: None,
        cache: CacheOptions::default(),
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

/// `HH:MMZ` of a Unix time, as the refusal says it.
fn clock(unix: u64) -> String {
    format!("{:02}:{:02}Z", unix % 86_400 / 3600, unix % 3600 / 60)
}

/// The `Retry-After` of a (lowercased) head, in seconds.
fn retry_after(head: &str) -> u64 {
    head.lines()
        .find_map(|l| l.strip_prefix("retry-after:"))
        .unwrap_or_else(|| panic!("no retry-after: {head}"))
        .trim()
        .parse()
        .unwrap()
}

const KEY_RUN: (&str, &str) = ("X-Cake-Caller-Kind", "key-run");

#[tokio::test]
async fn a_background_call_at_the_reserve_gets_a_429_and_github_never_sees_it() {
    let hub = start().await;
    let reset = now() + 600;
    hub.rates.set("core", 1500, reset);

    // the first call finds the pool unseen, so it goes; its answer says 1500 are left
    let (status, _, _) = on_socket(&hub.socket, "GET", "/user", &[], "").await;
    assert_eq!(status, 200);
    assert_eq!(hub.sent(), 1);

    let (status, head, body) = on_socket(&hub.socket, "GET", "/repos/o/r/pulls/7", &[], "").await;
    assert_eq!(status, 429);
    assert_eq!(hub.sent(), 1, "GitHub never saw it");
    assert!(head.contains("content-type: application/json"), "{head}");
    let wait = retry_after(&head);
    assert!(wait > 0 && wait <= 600, "{head}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["message"],
        format!("GitHub budget reserve reached: 1500 of 5000 core left until {}; key runs only.", clock(reset))
    );
    assert_eq!(v["refused"], "reserve");
    assert_eq!(v["resource"], "core");
    assert_eq!(v["remaining"], 1500);
    assert_eq!(v["reserve"], 1500);
    assert_eq!(v["reset"], reset);

    // a TCP caller is background unless it says otherwise
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/user", &[("X-Cake-Caller", "fleet-watch")], "").await;
    assert_eq!(status, 429);
    assert_eq!(hub.sent(), 1);

    let logged = lines(&hub.log);
    assert_eq!(logged.len(), 3);
    assert!(logged[0].get("refused").is_none(), "{}", logged[0]);
    assert_eq!(logged[0]["kind"], "background");
    for l in &logged[1..] {
        assert_eq!(l["refused"], "reserve", "{l}");
        assert_eq!(l["status"], 429, "{l}");
        assert_eq!(l["resource"], "core", "{l}");
        assert_eq!(l["remaining"], 1500, "{l}");
    }
    assert_eq!(logged[1]["path"], "/repos/o/r/pulls/7");

    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["calls"], 1, "{t}");
    assert_eq!(t["refused"], 2, "{t}");
    assert_eq!(t["callers"]["fleet-watch"]["calls"], 0, "{t}");
    assert_eq!(t["callers"]["fleet-watch"]["refused"]["reserve"], 1, "{t}");
}

#[tokio::test]
async fn a_key_run_spends_the_reserve_by_its_lease_or_on_tcp_by_its_header() {
    let hub = start().await;
    hub.rates.set("core", 1500, now() + 600);
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[], "").await.0, 200);
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[], "").await.0, 429);

    // on the socket the kernel names the caller: the header is not believed
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[KEY_RUN], "").await.0, 429);
    assert_eq!(hub.sent(), 1);

    // a lease held by this process (the socket's peer) makes it a key run, until it is dropped
    let held = lease::hold(&hub.leases).unwrap();
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[KEY_RUN], "").await.0, 200);
    assert_eq!(hub.sent(), 2);
    drop(held);
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[], "").await.0, 429);
    assert_eq!(hub.sent(), 2);

    // on TCP the header is believed
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/user", &[("X-Cake-Caller", "cake-land"), KEY_RUN], "").await;
    assert_eq!(status, 200);
    assert_eq!(hub.sent(), 3);

    // and GitHub never sees it
    for up in hub.seen.lock().unwrap().iter() {
        assert!(!up.to_ascii_lowercase().contains("x-cake-caller-kind"), "{up}");
    }
    let logged = lines(&hub.log);
    let kinds: Vec<(&str, Option<&str>)> = logged
        .iter()
        .map(|l| (l["kind"].as_str().unwrap(), l["refused"].as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("background", None),
            ("background", Some("reserve")),
            ("background", Some("reserve")),
            ("key-run", None),
            ("background", Some("reserve")),
            ("key-run", None),
        ]
    );
}

#[tokio::test]
async fn a_pool_not_yet_seen_is_no_reason_to_refuse() {
    let hub = start().await;
    hub.rates.set("core", 10, now() + 600);
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[], "").await.0, 200);
    assert_eq!(on_socket(&hub.socket, "GET", "/user", &[], "").await.0, 429);
    // core is at its reserve; graphql has not been seen
    let q = r#"{"query":"{ viewer { login } }"}"#;
    assert_eq!(on_socket(&hub.socket, "POST", "/graphql", &[], q).await.0, 200);
    // and GET /rate_limit spends nothing, so it always goes
    assert_eq!(on_socket(&hub.socket, "GET", "/rate_limit", &[], "").await.0, 200);
    assert_eq!(hub.sent(), 3);
}

#[tokio::test]
async fn a_rate_limit_answer_passing_through_updates_every_pool() {
    let hub = start().await;
    let reset = now() + 900;
    hub.rates.set("graphql", 100, reset);
    let who = [("X-Cake-Caller", "fleet-watch")];
    let (status, _, body) = on_tcp(hub.tcp, "GET", "/rate_limit", &who, "").await;
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["resources"]["graphql"]["remaining"], 100, "the answer comes back as it was: {body}");

    // the body was the only reading of graphql, and it holds the next background query
    let q = r#"{"query":"query PullsAndChecks { viewer { login } }"}"#;
    let (status, _, body) = on_tcp(hub.tcp, "POST", "/graphql", &who, q).await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(hub.sent(), 1);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["message"],
        format!("GitHub budget reserve reached: 100 of 5000 graphql left until {}; key runs only.", clock(reset))
    );
    assert_eq!(lines(&hub.log)[1]["op"], "PullsAndChecks");
}

#[tokio::test]
async fn a_caller_repeating_one_request_is_refused_as_a_loop_and_a_key_run_is_not() {
    let hub = start_with(3, None).await;
    let poller = ("X-Cake-Caller", "poller");
    for _ in 0..3 {
        assert_eq!(on_tcp(hub.tcp, "GET", "/repos/o/r/pulls/7", &[poller], "").await.0, 200);
    }
    let (status, head, body) = on_tcp(hub.tcp, "GET", "/repos/o/r/pulls/7", &[poller], "").await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(hub.sent(), 3, "GitHub never saw the fourth");
    let wait = retry_after(&head);
    assert!(wait > 0 && wait <= 60, "{head}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["message"],
        "Looping: GET /repos/o/r/pulls/7 was sent more than 3 times in 60 seconds by poller; refused until it slows down."
    );
    assert_eq!(v["refused"], "loop");
    assert_eq!(v["request"], "GET /repos/o/r/pulls/7");

    // another request, or another caller, is not this loop
    assert_eq!(on_tcp(hub.tcp, "GET", "/repos/o/r/pulls/8", &[poller], "").await.0, 200);
    assert_eq!(on_tcp(hub.tcp, "GET", "/repos/o/r/pulls/7", &[("X-Cake-Caller", "other")], "").await.0, 200);

    // one GraphQL query sent again and again is a loop; another query is not
    let q1 = r#"{"query":"query Q1 { viewer { login } }"}"#;
    for _ in 0..3 {
        assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &[poller], q1).await.0, 200);
    }
    let (status, _, body) = on_tcp(hub.tcp, "POST", "/graphql", &[poller], q1).await;
    assert_eq!(status, 429);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["request"], "POST /graphql (Q1)");
    let q2 = r#"{"query":"query Q2 { viewer { login } }"}"#;
    assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &[poller], q2).await.0, 200);
    // Budget counts the loop above the cache: the second and third Q1 were answered from the
    // cache, and still counted
    assert_eq!(hub.sent(), 7);

    // a key run is exempt
    for _ in 0..5 {
        assert_eq!(on_tcp(hub.tcp, "GET", "/repos/o/r/pulls/7", &[poller, KEY_RUN], "").await.0, 200);
    }
    assert_eq!(hub.sent(), 12);

    let refused: Vec<String> = lines(&hub.log)
        .iter()
        .filter_map(|l| l["refused"].as_str().map(str::to_string))
        .collect();
    assert_eq!(refused, ["loop", "loop"]);
    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["callers"]["poller"]["refused"]["loop"], 2, "{t}");
}

#[tokio::test]
async fn the_reserve_command_runs_once_a_window() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("events");
    let script = format!("echo \"$@\" >> '{}'", out.display());
    let hub = start_with(LOOP_LIMIT, Some(vec!["sh".into(), "-c".into(), script, "on-reserve".into()])).await;
    let land = [("X-Cake-Caller", "cake-land"), KEY_RUN];
    let first = now() + 600;
    hub.rates.set("core", 1400, first);
    assert_eq!(on_tcp(hub.tcp, "GET", "/user", &land, "").await.0, 200);
    // lower again in the same window: no second event
    hub.rates.set("core", 1399, first);
    assert_eq!(on_tcp(hub.tcp, "GET", "/user", &land, "").await.0, 200);
    assert_eq!(on_tcp(hub.tcp, "GET", "/user", &[("X-Cake-Caller", "fleet-watch")], "").await.0, 429);
    // the next window, at its reserve again: one more
    let next = first + 3600;
    hub.rates.set("core", 1300, next);
    assert_eq!(on_tcp(hub.tcp, "GET", "/user", &land, "").await.0, 200);

    // the command runs on its own thread: wait for it, then a little longer for any extra
    let read = || std::fs::read_to_string(&out).unwrap_or_default();
    for _ in 0..200 {
        if read().lines().count() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let text = read();
    let mut got: Vec<&str> = text.lines().collect();
    got.sort();
    assert_eq!(got, [format!("core 1300 {next}"), format!("core 1400 {first}")]);
}

#[tokio::test]
async fn a_repeat_get_is_revalidated_and_githubs_304_comes_back_as_the_kept_200() {
    let hub = start().await;
    let reset = now() + 600;
    hub.rates.set("core", 4000, reset);
    let path = "/cached/repos/o/r/pulls/7?per_page=100";
    let (status, head, body) = on_socket(&hub.socket, "GET", path, &[], "").await;
    assert_eq!((status, body.as_str()), (200, r#"{"login":"octocat"}"#));
    assert!(!head.contains("x-cake-cache"), "{head}");

    hub.rates.set("core", 3990, reset);
    let (status, head, body) = on_socket(&hub.socket, "GET", path, &[], "").await;
    assert_eq!(status, 200, "{head}");
    assert_eq!(body, r#"{"login":"octocat"}"#, "the kept body: the 304 had none");
    assert!(head.contains("\r\nx-cake-cache: revalidated"), "{head}");
    assert!(head.contains("\r\nx-ratelimit-remaining: 3990"), "the 304's fresh numbers: {head}");
    assert!(head.contains("\r\ncontent-type: application/json"), "{head}");

    // what GitHub saw: the first plain, the second conditional, both under the hub's token
    let seen: Vec<String> = hub.seen.lock().unwrap().iter().map(|r| r.to_ascii_lowercase()).collect();
    assert_eq!(seen.len(), 2);
    assert!(!seen[0].contains("if-none-match"), "{}", seen[0]);
    assert!(seen[1].contains("\r\nif-none-match: \"v1\"\r\n"), "{}", seen[1]);
    assert!(seen[1].contains(&format!("\r\nauthorization: token {HUB_TOKEN}\r\n")), "{}", seen[1]);

    // a caller's own If-None-Match goes as it came, and GitHub's 304 comes back as a 304
    let (status, head, _) = on_socket(&hub.socket, "GET", path, &[("If-None-Match", "\"v1\"")], "").await;
    assert_eq!(status, 304, "{head}");
    assert!(!head.contains("x-cake-cache"), "{head}");
    assert_eq!(hub.sent(), 3);

    // the spend log has the 304s as they were, the cache's marked
    let logged = lines(&hub.log);
    let got: Vec<(u64, Option<&str>)> = logged
        .iter()
        .map(|l| (l["status"].as_u64().unwrap(), l["cache"].as_str()))
        .collect();
    assert_eq!(got, [(200, None), (304, Some("revalidated")), (304, None)]);
    assert_eq!(logged[1]["remaining"], 3990);

    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["calls"], 3, "{t}");
    assert_eq!(t["cache"]["rest"]["kept"], 1, "{t}");
    assert_eq!(t["cache"]["rest"]["revalidated"], 1, "{t}");
}

#[tokio::test]
async fn a_background_graphql_query_is_answered_from_the_cache_and_a_key_run_is_not() {
    let hub = start().await;
    let q = r#"{"query":"query Viewer { viewer { login } }","variables":{"n":1}}"#;
    let bg = [("X-Cake-Caller", "fleet-watch")];
    let (status, _, first) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!(status, 200);
    let (status, head, again) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, again.as_str()), (200, first.as_str()));
    assert!(head.contains("\r\nx-cake-cache: ttl"), "{head}");
    assert_eq!(hub.sent(), 1, "GitHub never saw the second");

    // a key run's query goes
    let land = [("X-Cake-Caller", "cake-land"), KEY_RUN];
    let (_, head, _) = on_tcp(hub.tcp, "POST", "/graphql", &land, q).await;
    assert!(!head.contains("x-cake-cache"), "{head}");
    assert_eq!(hub.sent(), 2);

    // a mutation is never kept
    let m = r#"{"query":"mutation Star { addStar(input: {starrableId: \"x\"}) { clientMutationId } }"}"#;
    on_tcp(hub.tcp, "POST", "/graphql", &bg, m).await;
    let (_, head, _) = on_tcp(hub.tcp, "POST", "/graphql", &bg, m).await;
    assert!(!head.contains("x-cake-cache"), "{head}");
    assert_eq!(hub.sent(), 4);

    let logged = lines(&hub.log);
    assert_eq!(logged.len(), 5, "the hit is logged too");
    assert_eq!(logged[1]["cache"], "ttl");
    assert_eq!(logged[1]["op"], "Viewer");
    assert_eq!(logged[1]["caller"], "fleet-watch");
    assert!(logged[0].get("cache").is_none() && logged[2].get("cache").is_none());

    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["calls"], 4, "the hit was never sent: {t}");
    assert_eq!(t["cached"], 1, "{t}");
    assert_eq!(t["callers"]["fleet-watch"]["calls"], 3, "{t}");
    assert_eq!(t["callers"]["fleet-watch"]["cached"], 1, "{t}");
    assert_eq!(t["cache"]["graphql"]["hits"], 1, "{t}");
}

#[tokio::test]
async fn a_gh_query_that_accepts_gzip_is_kept_and_given_again_uncompressed() {
    let hub = start().await;
    let q = r#"{"query":"query Viewer { viewer { login } }"}"#;
    // gh's Go transport asks for gzip by itself
    let gh = [("X-Cake-Caller", "fleet-watch"), ("Accept-Encoding", "gzip")];
    let (status, head, first) = on_tcp(hub.tcp, "POST", "/graphql", &gh, q).await;
    assert_eq!((status, first.as_str()), (200, r#"{"data":{"viewer":{"login":"octocat"}}}"#), "{head}");
    assert!(!head.contains("content-encoding"), "{head}");
    let seen = hub.seen.lock().unwrap()[0].to_ascii_lowercase();
    assert!(!seen.contains("accept-encoding"), "GitHub was asked plain: {seen}");

    let (status, head, again) = on_tcp(hub.tcp, "POST", "/graphql", &gh, q).await;
    assert_eq!((status, again.as_str()), (200, first.as_str()));
    assert!(head.contains("\r\nx-cake-cache: ttl"), "{head}");
    assert_eq!(hub.sent(), 1, "GitHub never saw the second");

    // a key run's query goes as it came, and GitHub gzips the answer
    let land = [("X-Cake-Caller", "cake-land"), KEY_RUN, ("Accept-Encoding", "gzip")];
    let (status, head, _) = on_tcp(hub.tcp, "POST", "/graphql", &land, q).await;
    assert_eq!(status, 200, "{head}");
    assert!(head.contains("\r\ncontent-encoding: gzip"), "{head}");
    assert_eq!(hub.sent(), 2);
}
