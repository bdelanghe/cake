//! `cake hub proxy` end to end: the hub on a temp unix socket and a loopback port, in front of a
//! fake plain-http GitHub, driven with raw HTTP/1.1 the way gh sends it over `http_unix_socket`.
#![cfg(feature = "hub")]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cake_gh::hub::{CacheOptions, Hub, LOOP_LIMIT, Options, PaceOptions, UPSTREAM_TIMEOUT, lease, now};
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
struct Rates(Arc<Mutex<HashMap<&'static str, (u64, u64)>>>, Arc<Busy>);

/// How many `/slow…` requests (any method) the fake is answering now, and the most it ever was at once.
#[derive(Default)]
struct Busy {
    now: AtomicUsize,
    most: AtomicUsize,
}

impl Rates {
    fn most_at_once(&self) -> usize {
        self.1.most.load(Ordering::SeqCst)
    }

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
/// `GET /rate_limit` with the `core` and `graphql` pools in its body and no rate-limit headers
/// (compressed, as GitHub does, when the request accepts gzip: here a body that is not JSON,
/// with `Content-Encoding: gzip`), GraphQL answers gzipped when the request accepts it, and
/// keeps each request it saw, whole.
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
                if req.contains("query Slow ") {
                    // long enough for the same query to be asked again while this one is out
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                if req.split(' ').nth(1).is_some_and(|p| p.starts_with("/slow")) {
                    let n = left.1.now.fetch_add(1, Ordering::SeqCst) + 1;
                    left.1.most.fetch_max(n, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    left.1.now.fetch_sub(1, Ordering::SeqCst);
                }
                // under /secondary, GitHub's secondary rate limit, for two seconds
                let secondary = req.split(' ').nth(1).is_some_and(|p| p.starts_with("/secondary"));
                let accepts_gzip = req.to_ascii_lowercase().contains("\r\naccept-encoding: gzip");
                // an App pool's token (`ghs_…`) has its own rates, under `pool:core` and
                // `pool:graphql`; one starting `ghs_stale` is no longer taken
                let lower = req.to_ascii_lowercase();
                let pooled = lower.contains("\r\nauthorization: token ghs_");
                let stale = lower.contains("\r\nauthorization: token ghs_stale");
                let (status, resource, body) = if stale {
                    ("401 Unauthorized", None, r#"{"message":"Bad credentials"}"#.to_string())
                } else if req.starts_with("POST /graphql ") {
                    ("200 OK", Some("graphql"), r#"{"data":{"viewer":{"login":"octocat"}}}"#.to_string())
                } else if req.starts_with("GET /rate_limit ") && accepts_gzip {
                    ("200 OK", None, "gzipped bytes, not JSON".to_string())
                } else if req.starts_with("GET /rate_limit ") {
                    let body = format!(r#"{{"resources":{{"core":{},"graphql":{}}}}}"#, pool("core"), pool("graphql"));
                    ("200 OK", None, body)
                } else if secondary {
                    let says = r#"{"message":"You have exceeded a secondary rate limit. Please wait a few minutes before you try again."}"#;
                    ("403 Forbidden", Some("core"), says.to_string())
                } else if req.starts_with("GET /missing") {
                    ("404 Not Found", Some("core"), r#"{"message":"Not Found"}"#.to_string())
                } else if req.starts_with("GET /cached/") && req.to_ascii_lowercase().contains("\r\nif-none-match: \"v1\"\r\n") {
                    ("304 Not Modified", Some("core"), String::new())
                } else {
                    ("200 OK", Some("core"), r#"{"login":"octocat"}"#.to_string())
                };
                // `limited` set (to 429 or 403): GitHub refuses all but /rate_limit for its rate
                // limit, with Retry-After (one second, so that Pace's hold on the token ends inside a test) and no ETag
                let limited = left.0.lock().unwrap().get("limited").map(|l| l.0).filter(|_| resource.is_some());
                let (status, body) = match limited {
                    Some(403) => ("403 Forbidden", r#"{"message":"API rate limit exceeded"}"#.to_string()),
                    // GraphQL's own way: a 200 whose errors say RATE_LIMITED
                    Some(200) => (
                        "200 OK",
                        r#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"API rate limit already exceeded for user ID 1."}]}"#.to_string(),
                    ),
                    Some(_) => ("429 Too Many Requests", r#"{"message":"API rate limit exceeded"}"#.to_string()),
                    None => (status, body),
                };
                let mut headers = match resource {
                    Some(r) => {
                        let key = match (pooled, r) {
                            (true, "graphql") => "pool:graphql",
                            (true, _) => "pool:core",
                            (false, r) => r,
                        };
                        let (remaining, reset) = left.get(key);
                        format!(
                            "X-RateLimit-Limit: 5000\r\nX-RateLimit-Remaining: {remaining}\r\nX-RateLimit-Used: {}\r\nX-RateLimit-Reset: {reset}\r\nX-RateLimit-Resource: {r}\r\n",
                            5000 - remaining
                        )
                    }
                    None => String::new(),
                };
                if accepts_gzip && req.starts_with("GET /rate_limit ") {
                    headers.push_str("Content-Encoding: gzip\r\n");
                }
                // under /cached/, every answer has an ETag
                // under /secondary, a secondary limit's Retry-After instead
                let etag = match limited {
                    Some(_) => "Retry-After: 1\r\n",
                    None if secondary => "Retry-After: 2\r\n",
                    None if req.starts_with("GET /cached/") => "ETag: \"v1\"\r\n",
                    None => "",
                };
                // GraphQL answers vary as GitHub's do, and come gzipped when the request accepts it
                let graphql = req.starts_with("POST /graphql ");
                let vary = if graphql { "Vary: Accept, Accept-Encoding, X-Requested-With\r\n" } else { "" };
                let gzipped = graphql && accepts_gzip;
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

/// The owner the GitHub App read pools in these tests are for.
const POOL_OWNER: &str = "pool-owner";

/// A mint command (`sh -c`, so no file is executed) that prints `first` the first time it runs
/// and `then` after, and writes the owner it was given to `owners` in `dir`.
fn mint_command(dir: &Path, first: &str, then: &str) -> Vec<String> {
    let d = dir.display();
    let script = format!(
        r#"printf '%s\n' "$1" >> '{d}/owners'; if [ -e '{d}/minted' ]; then echo {then}; else : > '{d}/minted'; echo {first}; fi"#
    );
    vec!["sh".into(), "-c".into(), script, "mint".into()]
}

/// A hub in front of a fresh fake GitHub, with a read pool for [`POOL_OWNER`] minted by `mint`.
async fn start_pooled(mint: Vec<String>) -> Running {
    let (upstream, seen, rates) = fake_github().await;
    bind_on(format!("http://{upstream}"), seen, rates, move |o| {
        o.pools = vec![(POOL_OWNER.to_string(), mint)];
    })
    .await
}

/// The last request the fake GitHub saw, lowercased.
fn last_up(hub: &Running) -> String {
    hub.seen.lock().unwrap().last().unwrap().to_ascii_lowercase()
}

const BACKGROUND: (&str, &str) = ("X-Cake-Caller", "fleet-watch");
const FRESH: &str = "ghs_fresh0123456789abcdef";
const STALE: &str = "ghs_stale0123456789abcdef";

#[tokio::test]
async fn a_background_read_of_a_pool_owner_goes_under_the_pool_and_others_under_the_user() {
    let mint_dir = tempfile::tempdir().unwrap();
    let hub = start_pooled(mint_command(mint_dir.path(), FRESH, FRESH)).await;

    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/Pool-Owner/x", &[BACKGROUND], "").await;
    assert_eq!(status, 200);
    let up = last_up(&hub);
    assert!(up.contains(&format!("\r\nauthorization: token {FRESH}\r\n")), "{up}");
    assert!(!up.contains(HUB_TOKEN), "{up}");
    // the owner was the mint's last argument
    let owners = std::fs::read_to_string(mint_dir.path().join("owners")).unwrap();
    assert_eq!(owners, format!("{POOL_OWNER}\n"));

    // another owner, and a path with no owner: the user's token
    for path in ["/repos/someone-else/x", "/user"] {
        let (status, _, _) = on_tcp(hub.tcp, "GET", path, &[BACKGROUND], "").await;
        assert_eq!(status, 200);
        let up = last_up(&hub);
        assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{path}: {up}");
    }

    // a key run never reads under a pool
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/pool-owner/y", &[BACKGROUND, KEY_RUN], "").await;
    assert_eq!(status, 200);
    let up = last_up(&hub);
    assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{up}");
    assert_eq!(hub.sent(), 4);

    // the pool's calls are shown under its own name, apart from the user's, with no token
    let (status, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    assert_eq!(status, 200);
    assert!(!body.contains("ghs_"), "{body}");
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["calls"], 3, "{t}");
    assert_eq!(t["pools"][POOL_OWNER]["calls"], 1, "{t}");
    assert!(!std::fs::read_to_string(&hub.log).unwrap().contains("ghs_"));
}

#[tokio::test]
async fn a_graphql_read_naming_a_pool_goes_under_it_and_a_mutation_never_does() {
    let mint_dir = tempfile::tempdir().unwrap();
    let hub = start_pooled(mint_command(mint_dir.path(), FRESH, FRESH)).await;
    let named = ("X-Cake-Pool", POOL_OWNER);

    let q = r#"{"query":"query PoolRead { repository(owner: \"pool-owner\", name: \"x\") { id } }"}"#;
    let (status, _, _) = on_tcp(hub.tcp, "POST", "/graphql", &[BACKGROUND, named], q).await;
    assert_eq!(status, 200);
    let up = last_up(&hub);
    assert!(up.contains(&format!("\r\nauthorization: token {FRESH}\r\n")), "{up}");
    assert!(!up.contains("x-cake-pool"), "{up}");

    // without the header, a GraphQL read is the user's
    let q = r#"{"query":"query UserRead { repository(owner: \"pool-owner\", name: \"y\") { id } }"}"#;
    on_tcp(hub.tcp, "POST", "/graphql", &[BACKGROUND], q).await;
    let up = last_up(&hub);
    assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{up}");

    // a mutation carrying the header goes under the user's token, and the header goes nowhere
    let m = r#"{"query":"mutation Star { addStar(input: {starrableId: \"x\"}) { clientMutationId } }"}"#;
    let (status, _, _) = on_tcp(hub.tcp, "POST", "/graphql", &[BACKGROUND, named], m).await;
    assert_eq!(status, 200);
    let up = last_up(&hub);
    assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{up}");
    assert!(!up.contains("x-cake-pool"), "{up}");
    assert_eq!(hub.sent(), 3);
}

#[tokio::test]
async fn a_pool_out_of_budget_never_holds_the_users_writes() {
    let mint_dir = tempfile::tempdir().unwrap();
    let hub = start_pooled(mint_command(mint_dir.path(), FRESH, FRESH)).await;
    hub.rates.set("pool:core", 0, now() + 3600);

    // the pool's budget is seen to be out...
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/pool-owner/a", &[BACKGROUND], "").await;
    assert_eq!(status, 200);
    assert_eq!(hub.sent(), 1);
    // ...so the pool's next background read is refused at its reserve, and never sent
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/pool-owner/b", &[BACKGROUND], "").await;
    assert_ne!(status, 200);
    assert_eq!(hub.sent(), 1);

    // the user's write to the same owner goes at once, under the user's token
    let started = std::time::Instant::now();
    let (status, _, _) = on_tcp(hub.tcp, "POST", "/repos/pool-owner/a/issues", &[BACKGROUND], r#"{"title":"t"}"#).await;
    assert_eq!(status, 200);
    assert!(started.elapsed() < Duration::from_secs(5), "held {:?}", started.elapsed());
    let up = last_up(&hub);
    assert!(up.starts_with("post /repos/pool-owner/a/issues "), "{up}");
    assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{up}");
    // and a read of another owner is the user's, untouched by the pool's budget
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/someone-else/b", &[BACKGROUND], "").await;
    assert_eq!(status, 200);
    assert_eq!(hub.sent(), 3);
}

#[tokio::test]
async fn a_401_on_a_pool_read_mints_again_once_and_sends_the_get_again() {
    let mint_dir = tempfile::tempdir().unwrap();
    let hub = start_pooled(mint_command(mint_dir.path(), STALE, FRESH)).await;

    let (status, _, body) = on_tcp(hub.tcp, "GET", "/repos/pool-owner/x", &[BACKGROUND], "").await;
    assert_eq!(status, 200, "{body}");
    let seen = hub.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].to_ascii_lowercase().contains(&format!("authorization: token {STALE}")));
    assert!(seen[1].to_ascii_lowercase().contains(&format!("authorization: token {FRESH}")));
    assert!(seen[1].starts_with("GET /repos/pool-owner/x "), "{}", seen[1]);
    let owners = std::fs::read_to_string(mint_dir.path().join("owners")).unwrap();
    assert_eq!(owners.lines().count(), 2, "minted twice: {owners}");
}

#[tokio::test]
async fn a_failing_mint_falls_back_to_the_users_token() {
    let hub = start_pooled(vec!["sh".into(), "-c".into(), "echo not-a-token; exit 0".into(), "mint".into()]).await;
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/pool-owner/x", &[BACKGROUND], "").await;
    assert_eq!(status, 200);
    let up = last_up(&hub);
    assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{up}");

    let hub = start_pooled(vec!["sh".into(), "-c".into(), "exit 3".into(), "mint".into()]).await;
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/repos/pool-owner/x", &[BACKGROUND], "").await;
    assert_eq!(status, 200);
    let up = last_up(&hub);
    assert!(up.contains(HUB_TOKEN) && !up.contains("ghs_"), "{up}");
}

/// A hub's TCP listener and the key it wants (leaked, so the pair is `Copy`: tests only).
#[derive(Clone, Copy)]
struct Tcp {
    addr: SocketAddr,
    key: &'static str,
}

/// The TCP listener of `hub`, with the key read from its key file.
fn tcp_of(hub: &Hub) -> Tcp {
    let key = std::fs::read_to_string(hub.key_file().unwrap()).unwrap();
    Tcp {
        addr: hub.tcp_addr().unwrap(),
        key: Box::leak(key.into_boxed_str()),
    }
}

struct Running {
    /// the hub's own directory, made by the hub
    dir: PathBuf,
    socket: PathBuf,
    tcp: Tcp,
    log: PathBuf,
    leases: PathBuf,
    key: PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    rates: Rates,
    _dir: tempfile::TempDir,
}

impl Running {
    fn sent(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

/// What a test hub is bound with: a socket, a free loopback port, a log, a key file and a
/// key-run lease directory, all in `dir`, in front of `upstream`, with the default loop limit
/// and no `--on-reserve` command.
fn options(dir: &Path, upstream: String) -> Options {
    Options {
        socket: Some(dir.join("github.sock")),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        upstream,
        token: Some(HUB_TOKEN.into()),
        log: Some(dir.join("spend.jsonl")),
        key: Some(dir.join("hub.key")),
        upstream_timeout: UPSTREAM_TIMEOUT,
        leases: Some(dir.join("key-runs")),
        loop_limit: LOOP_LIMIT,
        on_reserve: None,
        cache: CacheOptions::default(),
        // no gap between writes where pacing is not what is tested
        pace: PaceOptions {
            write_gap: Duration::ZERO,
            ..PaceOptions::default()
        },
        passthrough: false,
        pools: Vec::new(),
        gated: Vec::new(),
    }
}

/// A hub on a temp socket and a free loopback port, in front of a fresh fake GitHub.
async fn start() -> Running {
    start_with(LOOP_LIMIT, None).await
}

/// [`start`], with this loop limit and `--on-reserve` command.
async fn start_with(loop_limit: usize, on_reserve: Option<Vec<String>>) -> Running {
    let (upstream, seen, rates) = fake_github().await;
    bind_on(format!("http://{upstream}"), seen, rates, |o| {
        o.loop_limit = loop_limit;
        o.on_reserve = on_reserve;
    })
    .await
}

/// A hub in front of `upstream`, waiting `timeout` for its answers.
async fn start_on(upstream: String, seen: Arc<Mutex<Vec<String>>>, timeout: Duration) -> Running {
    bind_on(upstream, seen, Rates::default(), |o| o.upstream_timeout = timeout).await
}

/// A hub in `hub/` of a fresh temp directory, bound with [`options`] as `adjust` leaves them,
/// and serving.
async fn bind_on(
    upstream: String,
    seen: Arc<Mutex<Vec<String>>>,
    rates: Rates,
    adjust: impl FnOnce(&mut Options),
) -> Running {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hub");
    let mut o = options(&dir, upstream);
    adjust(&mut o);
    let hub = Hub::bind(o).await.unwrap();
    let tcp = tcp_of(&hub);
    tokio::spawn(hub.run());
    Running {
        socket: dir.join("github.sock"),
        tcp,
        log: dir.join("spend.jsonl"),
        leases: dir.join("key-runs"),
        key: dir.join("hub.key"),
        dir,
        seen,
        rates,
        _dir: tmp,
    }
}

/// Write `req` whole, read the answer to the end (the hub closes after a `Connection: close`
/// request); the status, the head (lowercased) and the body.
async fn raw<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, req: &[u8]) -> (u16, String, String) {
    s.write_all(req).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut raw))
        .await
        .expect("the hub answers and hangs up")
        .unwrap();
    // lossy: a gzipped body is not text
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_ascii_lowercase(), body.to_string())
}

/// One request the way gh sends it (`Connection: close`, its own token), to `host`, plus `extra`
/// headers; returns the status, the head (lowercased) and the body.
async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    s: S,
    host: &str,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: token {CALLER_TOKEN}\r\nUser-Agent: {AGENT}\r\nX-Github-Api-Version: 2022-11-28\r\nAccept: application/vnd.github+json\r\nConnection: close\r\n"
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    raw(s, req.as_bytes()).await
}

/// [`on_tcp`] with the body chunked (no Content-Length), as a client that streams its body
/// sends it.
async fn on_tcp_chunked(t: Tcp, method: &str, path: &str, extra: &[(&str, &str)], body: &str) -> (u16, String, String) {
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nX-Cake-Hub-Key: {}\r\nUser-Agent: {AGENT}\r\nAccept: application/vnd.github+json\r\nConnection: close\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n",
        t.addr, t.key
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len()));
    raw(TcpStream::connect(t.addr).await.unwrap(), req.as_bytes()).await
}

/// On the socket, as gh sends it: `Host: api.github.com`.
async fn on_socket(p: &Path, method: &str, path: &str, extra: &[(&str, &str)], body: &str) -> (u16, String, String) {
    send(UnixStream::connect(p).await.unwrap(), "api.github.com", method, path, extra, body).await
}

/// On TCP with the hub's key, to `Host: 127.0.0.1:PORT`.
async fn on_tcp(t: Tcp, method: &str, path: &str, extra: &[(&str, &str)], body: &str) -> (u16, String, String) {
    let mut with_key = vec![("X-Cake-Hub-Key", t.key)];
    with_key.extend_from_slice(extra);
    let s = TcpStream::connect(t.addr).await.unwrap();
    send(s, &t.addr.to_string(), method, path, &with_key, body).await
}

/// On TCP to `host`, with exactly the `extra` headers (no key unless one is among them).
async fn on_tcp_as(t: Tcp, host: &str, method: &str, path: &str, extra: &[(&str, &str)]) -> (u16, String, String) {
    send(TcpStream::connect(t.addr).await.unwrap(), host, method, path, extra, "").await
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
    assert!(!up.contains("x-cake-hub-key") && !up.contains(hub.tcp.key), "the key stays with the hub: {up}");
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
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hub");
    let o = Options {
        socket: None,
        ..options(&dir, format!("http://{free}"))
    };
    let hub = Hub::bind(o).await.unwrap();
    let tcp = tcp_of(&hub);
    tokio::spawn(hub.run());
    let (status, _, body) = on_tcp(tcp, "GET", "/user", &[], "").await;
    assert_eq!(status, 502);
    assert!(body.starts_with("cake hub: the upstream could not be reached"), "{body}");
    assert!(!body.contains(HUB_TOKEN), "{body}");
    let l = &lines(&dir.join("spend.jsonl"))[0];
    assert_eq!(l["status"], 502);
    assert_eq!(l["from"], "hub", "the hub's own answer, not GitHub's");
}

/// A fake GitHub that takes each connection and never answers.
async fn silent_github() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (s, _) = l.accept().await.unwrap();
            held.push(s);
        }
    });
    addr
}

#[tokio::test]
async fn an_upstream_that_never_answers_is_a_504_and_logged_as_the_hubs() {
    let upstream = silent_github().await;
    let hub = start_on(format!("http://{upstream}"), Arc::default(), Duration::from_secs(1)).await;
    let asked = std::time::Instant::now();
    let (status, _, body) = on_socket(&hub.socket, "GET", "/user", &[], "").await;
    assert_eq!(status, 504, "{body}");
    assert!(body.starts_with("cake hub: the upstream sent no answer within"), "{body}");
    assert!(asked.elapsed() < Duration::from_secs(20), "the timeout, not the test's, ended it");
    let l = &lines(&hub.log)[0];
    assert_eq!(l["status"], 504);
    assert_eq!(l["from"], "hub");
}

#[tokio::test]
async fn a_slow_steady_upload_is_not_cut_off_by_the_upstream_timeout() {
    let (upstream, seen, _) = fake_github().await;
    let hub = start_on(format!("http://{upstream}"), seen, Duration::from_secs(1)).await;
    // ten pieces 300 ms apart: about three seconds in all, well past the one second the
    // exchange may stay quiet, but never quiet for that long
    let piece = "y".repeat(64 * 1024);
    let pieces = 10;
    let mut s = UnixStream::connect(&hub.socket).await.unwrap();
    let head = format!(
        "POST /repos/o/r/releases/1/assets?name=big.bin HTTP/1.1\r\nHost: uploads.github.com\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        piece.len() * pieces
    );
    s.write_all(head.as_bytes()).await.unwrap();
    for _ in 0..pieces {
        s.write_all(piece.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let (status, _, body) = raw(s, b"").await;
    assert_eq!(status, 200, "{body}");
    let seen = hub.seen.lock().unwrap().clone();
    let (_, sent) = seen[0].split_once("\r\n\r\n").unwrap();
    assert_eq!(sent.len(), piece.len() * pieces, "the whole upload reached the upstream");
}

#[tokio::test]
async fn an_answer_that_stalls_midway_is_ended() {
    // a fake GitHub that sends a head and the first bytes of a longer body, then nothing more,
    // holding the connection open
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = l.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        read_request(&mut s).await;
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 100\r\n\r\nfirst")
            .await
            .unwrap();
        s.flush().await.unwrap();
        std::future::pending::<()>().await;
    });
    let hub = start_on(format!("http://{upstream}"), Arc::default(), Duration::from_secs(1)).await;

    let mut s = UnixStream::connect(&hub.socket).await.unwrap();
    s.write_all(b"GET /user HTTP/1.1\r\nHost: api.github.com\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut got = Vec::new();
    let asked = std::time::Instant::now();
    // the hub hangs up: an end, or a reset, either way the read is over
    let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut got))
        .await
        .expect("the hub ended the stalled answer");
    assert!(asked.elapsed() < Duration::from_secs(20), "the quiet time, not the test's, ended it");
    let start = find(&got, b"\r\n\r\n").expect("the head came") + 4;
    assert_eq!(&got[start..], b"first", "{}", String::from_utf8_lossy(&got));
}

#[tokio::test]
async fn the_dir_the_socket_the_log_and_the_key_are_this_users_alone() {
    let hub = start().await;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&hub.dir), 0o700);
    assert_eq!(mode(&hub.socket), 0o600);
    assert_eq!(mode(&hub.key), 0o600);
    assert_eq!(mode(&hub.dir.join("hub.key.lock")), 0o600);
    assert!(!hub.dir.join("hub.key.new").exists(), "renamed into place");
    // the log is opened at bind, before any call
    assert_eq!(mode(&hub.log), 0o600);
    // SAFETY: getuid takes no arguments, cannot fail, and touches no memory of ours.
    let me = unsafe { libc::getuid() };
    for p in [&hub.dir, &hub.socket, &hub.key, &hub.log] {
        assert_eq!(std::fs::metadata(p).unwrap().uid(), me, "{} is this user's", p.display());
    }
    let key = std::fs::read_to_string(&hub.key).unwrap();
    assert_eq!(key.len(), 64, "{key:?}");
    assert!(key.bytes().all(|b| b.is_ascii_hexdigit()), "{key:?}");
    assert_eq!(key, hub.tcp.key);
}

#[tokio::test]
async fn an_open_log_is_tightened_and_an_open_dir_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hub");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = dir.join("spend.jsonl");
    std::fs::write(&log, "").unwrap();
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    let hub = Hub::bind(options(&dir, "http://127.0.0.1:9".into())).await.unwrap();
    assert_eq!(std::fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
    drop(hub);

    let open = tmp.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    let e = Hub::bind(options(&open, "http://127.0.0.1:9".into())).await.err().unwrap();
    assert!(format!("{e:#}").contains("is open to group or others"), "{e:#}");
    assert!(!open.join("github.sock").exists() && !open.join("hub.key").exists(), "nothing made in it");
    assert_eq!(
        std::fs::metadata(&open).unwrap().permissions().mode() & 0o777,
        0o755,
        "never loosened or tightened behind the user's back"
    );
}

#[tokio::test]
async fn bare_file_names_are_checked_in_the_current_directory() {
    // the one test that moves the process's current directory; every other test here names
    // absolute paths, so none of them reads it
    let tmp = tempfile::tempdir().unwrap();
    let open = tmp.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    let back = std::env::current_dir().unwrap();
    std::env::set_current_dir(&open).unwrap();
    let o = Options {
        socket: Some("github.sock".into()),
        log: Some("spend.jsonl".into()),
        key: Some("hub.key".into()),
        ..options(&open, "http://127.0.0.1:9".into())
    };
    let bound = Hub::bind(o).await;
    std::env::set_current_dir(back).unwrap();
    let e = bound.err().expect("a bare file name in an open directory is refused");
    assert!(format!("{e:#}").contains("is open to group or others"), "{e:#}");
    for f in ["github.sock", "spend.jsonl", "hub.key"] {
        assert!(!open.join(f).exists(), "{f} was made");
    }
}

#[tokio::test]
async fn tcp_without_the_key_is_refused_and_nothing_is_sent() {
    let hub = start().await;
    let host = hub.tcp.addr.to_string();
    // each names itself as gh would: a caller without the key is never named by its header
    let gh = ("X-Cake-Caller", "gh");
    let (status, _, body) = on_tcp_as(hub.tcp, &host, "GET", "/user", &[gh]).await;
    assert_eq!(status, 403);
    assert!(body.contains("no X-Cake-Hub-Key"), "{body}");
    let wrong = "0".repeat(64);
    let (status, _, body) = on_tcp_as(hub.tcp, &host, "GET", "/user", &[gh, ("X-Cake-Hub-Key", wrong.as_str())]).await;
    assert_eq!(status, 403);
    assert!(body.contains("not this hub's"), "{body}");
    // the totals are behind the key too
    let (status, _, _) = on_tcp_as(hub.tcp, &host, "GET", "/_cake/spend", &[gh]).await;
    assert_eq!(status, 403);
    assert!(hub.seen.lock().unwrap().is_empty(), "nothing reached GitHub");

    // one line for the three (the rest are counted on the next line, a minute on at the
    // soonest), named by the address alone
    let logged = lines(&hub.log);
    assert_eq!(logged.len(), 1, "{logged:?}");
    let l = &logged[0];
    assert_eq!(l["status"], 403, "{l}");
    assert_eq!(l["from"], "hub", "{l}");
    assert_eq!(l["refused"], "not let in", "{l}");
    assert_eq!(l["times"], 1, "{l}");
    assert_eq!(l["caller"], "127.0.0.1", "{l}");
    assert_eq!(l["agent"], Value::Null, "{l}");
    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["calls"], 0, "no refusal is in the totals: {t}");

    // with the key, the same call goes through
    let (status, _, _) = on_tcp(hub.tcp, "GET", "/user", &[gh], "").await;
    assert_eq!(status, 200);
    assert_eq!(hub.seen.lock().unwrap().len(), 1);
    let l = &lines(&hub.log)[1];
    assert_eq!((l["from"].as_str(), l["caller"].as_str()), (Some("upstream"), Some("gh")), "{l}");
}

#[tokio::test]
async fn a_browser_is_refused_on_either_listener() {
    let hub = start().await;
    for header in [("Origin", "https://evil.example"), ("Sec-Fetch-Site", "cross-site")] {
        let (status, _, body) = on_tcp(hub.tcp, "GET", "/user", &[header], "").await;
        assert_eq!(status, 403, "{header:?}");
        assert!(body.contains("from a browser"), "{body}");
        let (status, _, _) = on_socket(&hub.socket, "GET", "/user", &[header], "").await;
        assert_eq!(status, 403, "{header:?}");
    }
    assert!(hub.seen.lock().unwrap().is_empty(), "nothing reached GitHub");
}

#[tokio::test]
async fn a_host_off_the_list_is_refused_and_never_sent() {
    let hub = start().await;
    // on TCP only this machine's names, the key notwithstanding
    for host in ["evil.example", "api.github.com"] {
        let (status, _, body) = on_tcp_as(hub.tcp, host, "GET", "/user", &[("X-Cake-Hub-Key", hub.tcp.key)]).await;
        assert_eq!(status, 421, "{host}");
        assert!(body.contains(host), "the refusal names the Host: {body}");
    }
    let (status, _, _) =
        on_tcp_as(hub.tcp, "github.localhost:8443", "GET", "/user", &[("X-Cake-Hub-Key", hub.tcp.key)]).await;
    assert_eq!(status, 200, "github.localhost is this machine");

    // on the socket, the Host picks the upstream: github.com is not the API
    for host in ["github.com", "evil.example"] {
        let s = UnixStream::connect(&hub.socket).await.unwrap();
        let (status, _, body) = send(s, host, "GET", "/user", &[], "").await;
        assert_eq!(status, 421, "{host}");
        assert!(body.contains(host), "{body}");
    }
    assert_eq!(hub.seen.lock().unwrap().len(), 1, "only the github.localhost call was sent");
    // the two on the socket each a line; the two on TCP were not let in, so one line for both
    // (the second is counted on the next such line)
    let logged = lines(&hub.log);
    assert_eq!(logged.iter().filter(|l| l["status"] == 421 && l["from"] == "hub").count(), 3, "{logged:?}");
    assert_eq!(logged.iter().filter(|l| l["refused"] == "not let in" && l["times"] == 1).count(), 1, "{logged:?}");
}

#[tokio::test]
async fn uploads_github_com_goes_to_the_uploads_host() {
    let hub = start().await;
    let s = UnixStream::connect(&hub.socket).await.unwrap();
    let (status, _, _) = send(s, "uploads.github.com", "POST", "/repos/o/r/releases/1/assets?name=a.txt", &[], "{}").await;
    assert_eq!(status, 200);
    // with a fake upstream, uploads go to the fake too: that it was sent at all is the routing
    let seen = hub.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].starts_with("POST /repos/o/r/releases/1/assets?name=a.txt HTTP/1.1\r\n"), "{}", seen[0]);
}

#[tokio::test]
async fn a_second_authorization_and_a_proxy_authorization_never_reach_github() {
    let hub = start().await;
    let (status, _, _) = on_socket(
        &hub.socket,
        "GET",
        "/user",
        &[("Authorization", "token second-caller-token"), ("Proxy-Authorization", "Basic cHJveHk6cHc=")],
        "",
    )
    .await;
    assert_eq!(status, 200);
    let up = hub.seen.lock().unwrap()[0].to_ascii_lowercase();
    let auth: Vec<&str> = up.split("\r\n").filter(|l| l.starts_with("authorization:")).collect();
    assert_eq!(auth, [format!("authorization: token {HUB_TOKEN}")], "{up}");
    assert!(!up.contains("proxy-authorization") && !up.contains("cHJveHk6cHc=".to_ascii_lowercase().as_str()), "{up}");
    assert!(!up.contains("second-caller-token") && !up.contains(CALLER_TOKEN), "{up}");
}

#[tokio::test]
async fn connect_an_asterisk_and_an_absolute_target_are_refused() {
    let hub = start().await;
    let cases: [(&[u8], u16); 3] = [
        (b"CONNECT api.github.com:443 HTTP/1.1\r\nHost: api.github.com:443\r\nConnection: close\r\n\r\n", 405),
        (b"OPTIONS * HTTP/1.1\r\nHost: api.github.com\r\nConnection: close\r\n\r\n", 400),
        (b"GET https://api.github.com/user HTTP/1.1\r\nHost: api.github.com\r\nConnection: close\r\n\r\n", 400),
    ];
    for (req, want) in cases {
        let (status, _, body) = raw(UnixStream::connect(&hub.socket).await.unwrap(), req).await;
        assert_eq!(status, want, "{}: {body}", String::from_utf8_lossy(req));
    }
    assert!(hub.seen.lock().unwrap().is_empty(), "nothing reached GitHub");
    let logged = lines(&hub.log);
    assert_eq!(logged.len(), 3);
    assert!(logged.iter().all(|l| l["from"] == "hub"), "{logged:?}");
}

#[tokio::test]
async fn a_large_body_goes_on_whole() {
    let hub = start().await;
    // past what Spend peeks at, so it streams through untouched
    let query = format!(r#"{{"query":"query Big {{ viewer {{ login }} }}","variables":{{"pad":"{}"}}}}"#, "x".repeat(3 << 20));
    let (status, _, _) = on_socket(&hub.socket, "POST", "/graphql", &[], &query).await;
    assert_eq!(status, 200);
    let seen = hub.seen.lock().unwrap().clone();
    assert!(seen[0].ends_with(&query), "{} bytes came, {} sent", seen[0].len(), query.len());
    let l = &lines(&hub.log)[0];
    assert_eq!(l["op"], Value::Null, "too big to peek at");
    assert_eq!(l["status"], 200);
}

/// A chunked body as it came: its chunks' data, in order.
fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    loop {
        let (size, rest) = s.split_once("\r\n").expect("a chunk size line");
        let n = usize::from_str_radix(size.split(';').next().unwrap().trim(), 16).unwrap();
        if n == 0 {
            return out;
        }
        out.push_str(&rest[..n]);
        s = &rest[n + 2..];
    }
}

#[tokio::test]
async fn a_chunked_body_goes_on_whole() {
    let hub = start().await;
    let parts = [r#"{"title":"#, r#""chunked","#, r#""body":"in three"}"#];
    let mut req = String::from(
        "POST /repos/o/r/issues HTTP/1.1\r\nHost: api.github.com\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    for p in parts {
        req.push_str(&format!("{:x}\r\n{p}\r\n", p.len()));
    }
    req.push_str("0\r\n\r\n");
    let (status, _, _) = raw(UnixStream::connect(&hub.socket).await.unwrap(), req.as_bytes()).await;
    assert_eq!(status, 200);
    let seen = hub.seen.lock().unwrap().clone();
    let (head, body) = seen[0].split_once("\r\n\r\n").unwrap();
    // the hub frames the body afresh: chunked again, or with a length if it ever knows one
    let got = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        dechunk(body)
    } else {
        body.to_string()
    };
    assert_eq!(got, parts.concat(), "{}", seen[0]);
}

#[tokio::test]
async fn a_caller_that_stops_halfway_through_a_head_is_hung_up_on() {
    let hub = start().await;
    let mut s = UnixStream::connect(&hub.socket).await.unwrap();
    s.write_all(b"GET /user HTTP/1.1\r\nHost: api.git").await.unwrap();
    let asked = std::time::Instant::now();
    let mut got = Vec::new();
    // the hub's header read timeout is 30 s: this test waits that long
    let _ = tokio::time::timeout(Duration::from_secs(60), s.read_to_end(&mut got))
        .await
        .expect("the hub hung up");
    assert!(asked.elapsed() >= Duration::from_secs(25), "hung up by the timeout, not at once: {got:?}");
    assert!(hub.seen.lock().unwrap().is_empty(), "nothing reached GitHub");
}

#[tokio::test]
async fn an_answer_streams_back_as_it_comes() {
    // a fake GitHub that sends the first chunk, then waits to be told before the second
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = l.local_addr().unwrap();
    let go = Arc::new(tokio::sync::Notify::new());
    let told = go.clone();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        read_request(&mut s).await;
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nfirst\r\n")
            .await
            .unwrap();
        s.flush().await.unwrap();
        told.notified().await;
        s.write_all(b"6\r\nsecond\r\n0\r\n\r\n").await.unwrap();
        let _ = s.shutdown().await;
    });
    let hub = start_on(format!("http://{upstream}"), Arc::default(), UPSTREAM_TIMEOUT).await;

    let mut s = UnixStream::connect(&hub.socket).await.unwrap();
    s.write_all(b"GET /user HTTP/1.1\r\nHost: api.github.com\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut got = Vec::new();
    let mut chunk = [0u8; 4096];
    tokio::time::timeout(Duration::from_secs(10), async {
        while find(&got, b"first").is_none() {
            let n = s.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the hub hung up before the first chunk");
            got.extend_from_slice(&chunk[..n]);
        }
    })
    .await
    .expect("the first chunk came before the upstream sent the rest");
    assert!(find(&got, b"second").is_none());
    go.notify_one();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut got))
        .await
        .expect("the rest came once sent")
        .unwrap();
    assert!(find(&got, b"second").is_some(), "{}", String::from_utf8_lossy(&got));
}

#[tokio::test]
async fn the_hub_refuses_a_listener_off_this_machine_and_a_live_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hub");
    let opts = |socket: Option<PathBuf>, listen: &str| Options {
        socket,
        listen: Some(listen.parse().unwrap()),
        upstream: "http://127.0.0.1:9".into(),
        token: None,
        log: None,
        key: Some(dir.join("hub.key")),
        upstream_timeout: UPSTREAM_TIMEOUT,
        leases: None,
        loop_limit: LOOP_LIMIT,
        on_reserve: None,
        cache: CacheOptions::default(),
        pace: PaceOptions::default(),
        passthrough: false,
        pools: Vec::new(),
        gated: Vec::new(),
    };
    let e = Hub::bind(opts(None, "0.0.0.0:0")).await.err().unwrap();
    assert!(format!("{e}").contains("not a loopback address"), "{e}");
    let e = Hub::bind(Options { key: None, ..opts(None, "127.0.0.1:0") }).await.err().unwrap();
    assert!(format!("{e}").contains("needs a key file"), "{e}");

    let socket = dir.join("github.sock");
    let first = Hub::bind(opts(Some(socket.clone()), "127.0.0.1:0")).await.unwrap();
    let key = std::fs::read_to_string(dir.join("hub.key")).unwrap();
    // the same socket, without a TCP listener (so no key file): the socket is live
    let e = Hub::bind(Options { listen: None, ..opts(Some(socket.clone()), "127.0.0.1:0") })
        .await
        .err()
        .unwrap();
    assert!(format!("{e}").contains("already served"), "{e}");
    // another socket in the same directory would write the same key file: refused while the
    // first runs, before it binds anything
    let other = dir.join("other.sock");
    let e = Hub::bind(opts(Some(other.clone()), "127.0.0.1:0")).await.err().unwrap();
    assert!(format!("{e}").contains("key file of another hub"), "{e}");
    assert!(!other.exists(), "nothing bound");
    assert_eq!(
        std::fs::read_to_string(dir.join("hub.key")).unwrap(),
        key,
        "a hub that failed to start leaves the running one's key"
    );
    drop(first);
    // the hub that bound it is gone: its socket file is replaced, and the key is new
    Hub::bind(opts(Some(socket), "127.0.0.1:0")).await.unwrap();
    assert_ne!(std::fs::read_to_string(dir.join("hub.key")).unwrap(), key);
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
async fn a_rate_limit_answer_is_read_when_the_caller_asks_for_gzip() {
    let hub = start().await;
    let reset = now() + 900;
    hub.rates.set("graphql", 100, reset);
    // gh's Go transport asks for gzip; GitHub would compress the answer, and the hub decodes nothing
    let who = [("X-Cake-Caller", "fleet-watch"), ("Accept-Encoding", "gzip")];
    let (status, head, body) = on_tcp(hub.tcp, "GET", "/rate_limit", &who, "").await;
    assert_eq!(status, 200);
    assert!(!head.contains("content-encoding"), "{head}");
    let v: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert_eq!(v["resources"]["graphql"]["remaining"], 100, "{body}");
    let up = hub.seen.lock().unwrap()[0].to_ascii_lowercase();
    assert!(!up.contains("accept-encoding"), "{up}");

    // graphql was learned from the body, so the next background query is held
    let q = r#"{"query":"{ viewer { login } }"}"#;
    assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &[("X-Cake-Caller", "fleet-watch")], q).await.0, 429);
    assert_eq!(hub.sent(), 1);
}

#[tokio::test]
async fn rate_limit_through_the_hub_says_the_emptier_graphql_counter() {
    let hub = start().await;
    let who = [("X-Cake-Caller", "fleet-watch")];
    // GraphQL answers name one counter, empty until its reset
    let repo = now() + 2400;
    hub.rates.set("graphql", 0, repo);
    let q = r#"{"query":"query Pulls { repository(owner: \"o\", name: \"r\") { id } }"}"#;
    assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &who, q).await.0, 200);
    // and GitHub's rate_limit reads another, thousands left
    let viewer = now() + 600;
    hub.rates.set("graphql", 3837, viewer);
    let (status, head, body) = on_tcp(hub.tcp, "GET", "/rate_limit", &who, "").await;
    assert_eq!(status, 200);
    assert!(head.to_ascii_lowercase().contains("\r\nx-cake-rate-limit: emptiest-window"), "{head}");
    let v: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert_eq!(v["resources"]["graphql"]["remaining"], 0, "{body}");
    assert_eq!(v["resources"]["graphql"]["reset"], repo, "{body}");
    assert_eq!(v["resources"]["core"]["remaining"], 4321, "core is as GitHub said: {body}");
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
async fn a_request_whose_body_was_not_read_is_never_counted_as_a_loop() {
    let hub = start_with(3, None).await;
    let poller = ("X-Cake-Caller", "poller");
    // a streamed (chunked) GraphQL body is not read: different queries, and the same one again,
    // cannot be told apart, so none of them is refused
    for i in 0..5 {
        let q = format!(r#"{{"query":"query Q{i} {{ viewer {{ login }} }}"}}"#);
        assert_eq!(on_tcp_chunked(hub.tcp, "POST", "/graphql", &[poller], &q).await.0, 200, "query {i}");
    }
    let same = r#"{"query":"query Same { viewer { login } }"}"#;
    for i in 0..5 {
        assert_eq!(on_tcp_chunked(hub.tcp, "POST", "/graphql", &[poller], same).await.0, 200, "send {i}");
    }
    // the cache (below Budget) reads a small streamed query: the repeats are answered from it
    assert_eq!(hub.sent(), 6);

    // a REST write's small body is read: different comments are different requests
    let comments = "/repos/o/r/issues/7/comments";
    for i in 0..5 {
        let c = format!(r#"{{"body":"comment {i}"}}"#);
        assert_eq!(on_tcp(hub.tcp, "POST", comments, &[poller], &c).await.0, 200, "comment {i}");
    }
    // and one comment sent again and again is a loop
    let c = r#"{"body":"again"}"#;
    for _ in 0..3 {
        assert_eq!(on_tcp(hub.tcp, "POST", comments, &[poller], c).await.0, 200);
    }
    assert_eq!(on_tcp(hub.tcp, "POST", comments, &[poller], c).await.0, 429);
    assert_eq!(hub.sent(), 14);
}

#[tokio::test]
async fn the_reserve_command_runs_once_a_window() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("events");
    let script = format!("printf '%s\\n' \"$*\" >> '{}'", out.display());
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
    assert_eq!(got, [format!("-- core 1300 {next}"), format!("-- core 1400 {first}")]);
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
async fn the_same_query_asked_while_it_is_out_waits_for_that_answer() {
    let hub = start().await;
    let bg = [("X-Cake-Caller", "fleet-watch")];
    // spaced and commented differently: the same query
    let a = r#"{"query":"query Slow { viewer { login } }"}"#;
    let b = r#"{"query":"query Slow {\n  viewer { # who\n    login\n  }\n}"}"#;
    let (r1, r2, r3, r4) = tokio::join!(
        on_tcp(hub.tcp, "POST", "/graphql", &bg, a),
        on_tcp(hub.tcp, "POST", "/graphql", &bg, a),
        on_tcp(hub.tcp, "POST", "/graphql", &bg, b),
        on_tcp(hub.tcp, "POST", "/graphql", &bg, b),
    );
    for (status, head, body) in [&r1, &r2, &r3, &r4] {
        assert_eq!((*status, body.as_str()), (200, r#"{"data":{"viewer":{"login":"octocat"}}}"#), "{head}");
    }
    assert_eq!(hub.sent(), 1, "GitHub saw the query once");
    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["cache"]["graphql"]["hits"], 3, "{t}");
    assert_eq!(t["cache"]["graphql"]["coalesced"], 3, "{t}");

    // a key run's query is never held back
    let land = [("X-Cake-Caller", "cake-land"), KEY_RUN];
    let (k1, k2) = tokio::join!(
        on_tcp(hub.tcp, "POST", "/graphql", &land, a),
        on_tcp(hub.tcp, "POST", "/graphql", &land, a),
    );
    assert_eq!((k1.0, k2.0), (200, 200));
    assert_eq!(hub.sent(), 3);
}

#[tokio::test]
async fn a_streamed_query_as_gh_input_sends_it_is_read_named_and_kept() {
    let hub = start().await;
    // `gh api graphql --input -` streams its body: chunked, no Content-Length
    let q = r#"{"query":"query Shop { viewer { login } }","variables":{"owner":"o"}}"#;
    let bg = [("X-Cake-Caller", "cake-shop")];
    let (status, _, first) = on_tcp_chunked(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!(status, 200);
    let seen = hub.seen.lock().unwrap()[0].clone();
    assert!(seen.ends_with(q), "the query went on whole: {seen}");
    let lower = seen.to_ascii_lowercase();
    assert!(lower.contains(&format!("content-length: {}", q.len())), "{seen}");
    assert!(!lower.contains("transfer-encoding"), "{seen}");

    let (status, head, again) = on_tcp_chunked(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, again.as_str()), (200, first.as_str()));
    assert!(head.contains("\r\nx-cake-cache: ttl"), "{head}");
    assert_eq!(hub.sent(), 1, "GitHub never saw the second");

    let logged = lines(&hub.log);
    assert_eq!(logged[0]["op"], "Shop", "{logged:?}");
    assert_eq!(logged[1]["cache"], "ttl", "{logged:?}");

    // a streamed mutation still drops what is kept
    let m = r#"{"query":"mutation Star { addStar(input: {starrableId: \"x\"}) { clientMutationId } }"}"#;
    on_tcp_chunked(hub.tcp, "POST", "/graphql", &bg, m).await;
    let (_, head, _) = on_tcp_chunked(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert!(!head.contains("x-cake-cache"), "{head}");
    assert_eq!(hub.sent(), 3);
}

#[tokio::test]
async fn a_streamed_body_past_the_peek_limit_goes_on_whole() {
    let hub = start().await;
    let query = format!(r#"{{"query":"query Big {{ viewer {{ login }} }}","variables":{{"pad":"{}"}}}}"#, "x".repeat(200 << 10));
    let (status, _, _) = on_tcp_chunked(hub.tcp, "POST", "/graphql", &[("X-Cake-Caller", "cake-shop")], &query).await;
    assert_eq!(status, 200);
    let seen = hub.seen.lock().unwrap()[0].clone();
    let (_, body) = seen.split_once("\r\n\r\n").expect("a head and a body");
    assert_eq!(dechunk(body), query, "every byte went on, in order");
    assert_eq!(lines(&hub.log)[0]["op"], Value::Null, "too big to peek at");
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

#[tokio::test]
async fn a_passthrough_hub_refuses_to_hold_a_token() {
    let tmp = tempfile::tempdir().unwrap();
    // options() gives the hub HUB_TOKEN
    let o = Options {
        passthrough: true,
        ..options(&tmp.path().join("hub"), "http://127.0.0.1:9".into())
    };
    let e = Hub::bind(o).await.err().unwrap();
    assert!(format!("{e}").contains("holds no token"), "{e}");
}

#[tokio::test]
async fn a_passthrough_hub_sends_each_callers_own_token_and_never_one_of_its_own() {
    let (upstream, seen, rates) = fake_github().await;
    let hub = bind_on(format!("http://{upstream}"), seen, rates, |o| {
        o.passthrough = true;
        o.token = None;
        o.leases = None;
    })
    .await;
    // on TCP with the hub's key, by the name the localhost Caddy serves it under, with exactly
    // the Authorization given (`send` always adds one of its own)
    let get = |auth: &str| {
        format!(
            "GET /user HTTP/1.1\r\nHost: gh-passthrough.localhost:8180\r\nX-Cake-Hub-Key: {}\r\n{auth}User-Agent: {AGENT}\r\nAccept: application/vnd.github+json\r\nConnection: close\r\n\r\n",
            hub.tcp.key
        )
    };
    let tcp = || TcpStream::connect(hub.tcp.addr);
    let (status, _, body) = raw(tcp().await.unwrap(), get("Authorization: token caller-a\r\n").as_bytes()).await;
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = raw(tcp().await.unwrap(), get("").as_bytes()).await;
    assert_eq!(status, 200, "no token is a caller of its own: {body}");

    let seen: Vec<String> = hub.seen.lock().unwrap().iter().map(|r| r.to_ascii_lowercase()).collect();
    assert_eq!(seen.len(), 2);
    let auth = |r: &str| -> Vec<String> {
        r.split("\r\n").filter(|l| l.starts_with("authorization:")).map(String::from).collect()
    };
    assert_eq!(auth(&seen[0]), ["authorization: token caller-a"], "the caller's own, alone: {}", seen[0]);
    assert!(auth(&seen[1]).is_empty(), "the hub adds none of its own: {}", seen[1]);
    for r in &seen {
        assert!(!r.contains(&HUB_TOKEN.to_ascii_lowercase()), "{r}");
        assert!(!r.contains("x-cake-hub-key") && !r.contains(hub.tcp.key), "the key stays with the hub: {r}");
    }
}

#[tokio::test]
async fn on_a_passthrough_hub_a_pool_owners_background_read_goes_under_the_pool_and_the_rest_under_the_callers_token() {
    let mint_dir = tempfile::tempdir().unwrap();
    let mint = mint_command(mint_dir.path(), FRESH, FRESH);
    let (upstream, seen, rates) = fake_github().await;
    let hub = bind_on(format!("http://{upstream}"), seen, rates, move |o| {
        o.passthrough = true;
        o.token = None;
        o.leases = None;
        o.pools = vec![(POOL_OWNER.to_string(), mint)];
    })
    .await;
    let get = |path: &str| {
        format!(
            "GET {path} HTTP/1.1\r\nHost: gh-passthrough.localhost:8180\r\nX-Cake-Hub-Key: {}\r\nAuthorization: token caller-a\r\nUser-Agent: {AGENT}\r\nAccept: application/vnd.github+json\r\nConnection: close\r\n\r\n",
            hub.tcp.key
        )
    };
    let auth = |r: &str| -> Vec<String> {
        r.split("\r\n").filter(|l| l.starts_with("authorization:")).map(String::from).collect()
    };
    for (path, want) in [
        ("/repos/Pool-Owner/x", format!("authorization: token {}", FRESH.to_ascii_lowercase())),
        ("/repos/someone-else/x", "authorization: token caller-a".to_string()),
    ] {
        let (status, _, body) = raw(TcpStream::connect(hub.tcp.addr).await.unwrap(), get(path).as_bytes()).await;
        assert_eq!(status, 200, "{path}: {body}");
        let up = last_up(&hub);
        assert_eq!(auth(&up), [want], "{path}: one Authorization, the right one: {up}");
    }
    assert_eq!(hub.sent(), 2);
}

/// The stack another proxy mounts (galaxy's http-proxy), called as a Tower service: each
/// caller's own token reaches GitHub, and no caller revalidates or is given what another's
/// token fetched.
mod passthrough {
    use std::sync::Arc;

    use cake_gh::hub::{Book, CacheOptions, CacheStore, Limits, SPEND_PATH, Stack, full, now, passthrough_stack};
    use http::Request;
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower_service::Service;

    use std::time::{Duration, Instant};

    use super::fake_github;

    #[tokio::test]
    async fn each_callers_token_reaches_github_and_its_answers_stay_its_own() {
        let (addr, seen, _) = fake_github().await;
        let store = Arc::new(CacheStore::new(CacheOptions::default()));
        let limits = Arc::new(Limits::new(0, None));
        let mut svc =
            passthrough_stack(&format!("http://{addr}"), Arc::new(Book::default()), limits, None, store).unwrap();
        let mut get = async |token: &str| {
            let req = Request::get("/cached/user")
                .header("host", "api.github.com")
                .header("authorization", token)
                .body(full(""))
                .unwrap();
            std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
            let res = svc.call(req).await.unwrap();
            let status = res.status();
            let cache = res.headers().get("x-cake-cache").map(|v| v.to_str().unwrap().to_string());
            let body = res.into_body().collect().await.unwrap().to_bytes();
            (status.as_u16(), cache, String::from_utf8(body.to_vec()).unwrap())
        };
        assert_eq!(get("token caller-a").await, (200, None, r#"{"login":"octocat"}"#.into()));
        assert_eq!(get("token caller-b").await, (200, None, r#"{"login":"octocat"}"#.into()));
        let (status, cache, _) = get("token caller-a").await;
        assert_eq!((status, cache.as_deref()), (200, Some("revalidated")));

        let seen: Vec<String> = seen.lock().unwrap().iter().map(|r| r.to_ascii_lowercase()).collect();
        assert_eq!(seen.len(), 3);
        let auth = |r: &str| -> Vec<String> {
            r.split("\r\n").filter(|l| l.starts_with("authorization:")).map(String::from).collect()
        };
        assert_eq!(auth(&seen[0]), ["authorization: token caller-a"], "{}", seen[0]);
        assert_eq!(auth(&seen[1]), ["authorization: token caller-b"], "{}", seen[1]);
        assert!(!seen[1].contains("if-none-match"), "b had nothing of its own to revalidate: {}", seen[1]);
        assert_eq!(auth(&seen[2]), ["authorization: token caller-a"], "{}", seen[2]);
        assert!(seen[2].contains("\r\nif-none-match: \"v1\"\r\n"), "a revalidates its own: {}", seen[2]);
    }

    /// One call through the stack under `token`: its status and body.
    async fn call(svc: &mut Stack, path: &str, token: &str) -> (u16, String) {
        let req = Request::get(path)
            .header("host", "api.github.com")
            .header("authorization", token)
            .body(full(""))
            .unwrap();
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
        let res = svc.call(req).await.unwrap();
        let status = res.status().as_u16();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    fn passthrough(addr: std::net::SocketAddr) -> Stack {
        let store = Arc::new(CacheStore::new(CacheOptions::default()));
        let limits = Arc::new(Limits::new(0, None));
        passthrough_stack(&format!("http://{addr}"), Arc::new(Book::default()), limits, None, store).unwrap()
    }

    #[tokio::test]
    async fn one_token_at_its_reserve_never_refuses_another_tokens_request() {
        let (addr, seen, rates) = fake_github().await;
        let mut svc = passthrough(addr);
        let reset = now() + 3600;
        rates.set("core", 0, reset);
        assert_eq!(call(&mut svc, "/repos/o/r", "token caller-a").await.0, 200);
        let (status, body) = call(&mut svc, "/repos/o/r", "token caller-a").await;
        assert_eq!(status, 429, "a's pool is empty: {body}");
        assert!(body.contains(r#""refused":"reserve""#), "{body}");
        assert_eq!(seen.lock().unwrap().len(), 1, "a's refused request was never sent");

        rates.set("core", 4321, reset);
        assert_eq!(call(&mut svc, "/repos/o/r", "token caller-b").await.0, 200, "b has its own pool");
        assert_eq!(call(&mut svc, "/repos/o/r", "token caller-b").await.0, 200);
        assert_eq!(seen.lock().unwrap().len(), 3, "both of b's requests were sent");
        assert_eq!(call(&mut svc, "/repos/o/r", "token caller-a").await.0, 429, "a is still at its reserve");
        assert_eq!(call(&mut svc, "/repos/o/r", "").await.0, 200, "no token is an identity of its own");
    }

    #[tokio::test]
    async fn each_token_sees_only_its_own_calls_in_spend() {
        let (addr, _, rates) = fake_github().await;
        let mut svc = passthrough(addr);
        let reset = now() + 3600;
        rates.set("core", 0, reset);
        assert_eq!(call(&mut svc, "/repos/o/a", "token caller-a").await.0, 200);
        assert_eq!(call(&mut svc, "/repos/o/a", "token caller-a").await.0, 429);
        rates.set("core", 4321, reset);
        for _ in 0..3 {
            assert_eq!(call(&mut svc, "/repos/o/b", "token caller-b").await.0, 200);
        }
        let spend = async |svc: &mut Stack, token: &str| -> Value {
            let (status, body) = call(svc, SPEND_PATH, token).await;
            assert_eq!(status, 200, "{body}");
            assert!(!body.contains("caller-"), "no token in the view: {body}");
            serde_json::from_str(&body).unwrap()
        };
        let a = spend(&mut svc, "token caller-a").await;
        assert_eq!((a["calls"].as_u64(), a["refused"].as_u64()), (Some(1), Some(1)), "{a}");
        assert_eq!(a["resources"]["core"]["remaining"].as_u64(), Some(0), "{a}");
        let b = spend(&mut svc, "token caller-b").await;
        assert_eq!((b["calls"].as_u64(), b["refused"].as_u64()), (Some(3), Some(0)), "{b}");
        assert_eq!(b["resources"]["core"]["remaining"].as_u64(), Some(4321), "{b}");
        let none = spend(&mut svc, "token caller-c").await;
        assert_eq!((none["calls"].as_u64(), none["refused"].as_u64()), (Some(0), Some(0)), "{none}");
    }

    /// One request through its own clone of the stack, as `method` with `body` under `token`:
    /// its status, its `x-cake-cache`, and its body.
    async fn ask(
        mut svc: Stack,
        method: &'static str,
        path: &'static str,
        token: &'static str,
        body: &'static str,
    ) -> (u16, Option<String>, String) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "api.github.com")
            .header("authorization", token)
            .header("content-length", body.len())
            .body(full(body))
            .unwrap();
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
        let res = svc.call(req).await.unwrap();
        let status = res.status().as_u16();
        let cache = res.headers().get("x-cake-cache").map(|v| v.to_str().unwrap().to_string());
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, cache, String::from_utf8(body.to_vec()).unwrap())
    }

    const COMMENT: &str = "/repos/o/r/issues/1/comments";

    #[tokio::test]
    async fn two_writes_from_one_token_reach_github_one_at_a_time() {
        let (addr, seen, rates) = fake_github().await;
        let svc = passthrough(addr);
        let started = Instant::now();
        let one = tokio::spawn(ask(svc.clone(), "POST", "/slow/one", "token caller-a", "{}"));
        let two = tokio::spawn(ask(svc.clone(), "POST", "/slow/two", "token caller-a", "{}"));
        assert_eq!(one.await.unwrap().0, 200);
        assert_eq!(two.await.unwrap().0, 200);
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(rates.most_at_once(), 1, "the second write waited for the first");
        assert!(started.elapsed() >= Duration::from_secs(1), "a second apart: {:?}", started.elapsed());
    }

    #[tokio::test]
    async fn reads_from_one_token_reach_github_one_at_a_time_and_another_tokens_go_beside_them() {
        let (addr, seen, rates) = fake_github().await;
        let svc = passthrough(addr);
        let one = tokio::spawn(ask(svc.clone(), "GET", "/slow/one", "token caller-a", ""));
        let two = tokio::spawn(ask(svc.clone(), "GET", "/slow/two", "token caller-a", ""));
        assert_eq!(one.await.unwrap().0, 200);
        assert_eq!(two.await.unwrap().0, 200);
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(rates.most_at_once(), 1, "the second read waited for the first");

        // one token's queue never holds another's
        let (addr, _, rates) = fake_github().await;
        let svc = passthrough(addr);
        let a = tokio::spawn(ask(svc.clone(), "GET", "/slow/one", "token caller-a", ""));
        let b = tokio::spawn(ask(svc.clone(), "GET", "/slow/two", "token caller-b", ""));
        assert_eq!((a.await.unwrap().0, b.await.unwrap().0), (200, 200));
        assert_eq!(rates.most_at_once(), 2, "two tokens' reads went side by side");
    }

    #[tokio::test]
    async fn a_secondary_limit_holds_that_tokens_next_write_and_no_other_tokens() {
        let (addr, seen, _) = fake_github().await;
        let svc = passthrough(addr);
        let (status, _, body) = ask(svc.clone(), "POST", "/secondary", "token caller-a", "{}").await;
        assert_eq!(status, 403, "GitHub's answer comes back as it came: {body}");
        assert!(body.contains("secondary rate limit"), "{body}");
        let held = Instant::now();
        assert_eq!(ask(svc.clone(), "POST", COMMENT, "token caller-b", "{}").await.0, 200);
        assert!(held.elapsed() < Duration::from_millis(500), "b is not held: {:?}", held.elapsed());
        assert_eq!(ask(svc.clone(), "POST", COMMENT, "token caller-a", "{}").await.0, 200);
        assert!(held.elapsed() >= Duration::from_millis(1900), "a waited out Retry-After: {:?}", held.elapsed());
        assert_eq!(seen.lock().unwrap().len(), 3, "nothing was sent again");
    }

    #[tokio::test]
    async fn a_cache_hit_does_not_wait_on_a_hold() {
        let (addr, _, _) = fake_github().await;
        let svc = passthrough(addr);
        let q = r#"{"query":"query Viewer { viewer { login } }"}"#;
        let (status, cache, _) = ask(svc.clone(), "POST", "/graphql", "token caller-a", q).await;
        assert_eq!((status, cache), (200, None));
        assert_eq!(ask(svc.clone(), "GET", "/secondary", "token caller-a", "").await.0, 403);
        let held = Instant::now();
        let (status, cache, _) = ask(svc.clone(), "POST", "/graphql", "token caller-a", q).await;
        assert_eq!((status, cache.as_deref()), (200, Some("ttl")));
        assert!(held.elapsed() < Duration::from_millis(500), "the hit did not wait: {:?}", held.elapsed());
        assert_eq!(ask(svc.clone(), "GET", "/repos/o/r", "token caller-a", "").await.0, 200);
        assert!(held.elapsed() >= Duration::from_millis(1500), "a read upstream did: {:?}", held.elapsed());
    }

    #[tokio::test]
    async fn a_write_with_the_budget_out_waits_for_the_reset_and_shows_as_held() {
        let (addr, seen, rates) = fake_github().await;
        let svc = passthrough(addr);
        let reset = now() + 2;
        rates.set("core", 0, reset);
        assert_eq!(ask(svc.clone(), "GET", "/repos/o/r", "token caller-a", "").await.0, 200);
        assert_eq!(ask(svc.clone(), "GET", "/repos/o/r", "token caller-a", "").await.0, 429, "a read still gets the reserve's 429");
        let started = Instant::now();
        let write = tokio::spawn(ask(svc.clone(), "POST", COMMENT, "token caller-a", r#"{"body":"hi"}"#));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (status, _, body) = ask(svc.clone(), "GET", SPEND_PATH, "token caller-a", "").await;
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["held"]["writes"].as_u64(), Some(1), "{v}");
        assert!(v["held"]["reset"].as_u64().is_some_and(|r| r >= reset), "{v}");
        assert!(v["held"]["reset_at"].as_str().is_some_and(|s| s.ends_with('Z')), "{v}");
        let (_, _, other) = ask(svc.clone(), "GET", SPEND_PATH, "token caller-b", "").await;
        let other: Value = serde_json::from_str(&other).unwrap();
        assert_eq!(other["held"]["writes"].as_u64(), Some(0), "b sees only its own: {other}");
        assert_eq!(seen.lock().unwrap().len(), 1, "the write has not gone yet");

        let (status, _, body) = write.await.unwrap();
        assert_eq!(status, 200, "the write went after the reset, not a 429: {body}");
        assert!(started.elapsed() >= Duration::from_secs(1), "{:?}", started.elapsed());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[1].starts_with("POST /repos/o/r/issues/1/comments "), "{}", seen[1]);
    }

    #[tokio::test]
    async fn a_tokens_stale_copy_is_never_given_to_another_token() {
        let (addr, seen, rates) = fake_github().await;
        let mut svc = passthrough(addr);
        let (status, kept) = call(&mut svc, "/cached/user", "token caller-a").await;
        assert_eq!(status, 200);

        rates.set("limited", 429, 0);
        let (status, body) = call(&mut svc, "/cached/user", "token caller-a").await;
        assert_eq!((status, body.as_str()), (200, kept.as_str()), "a is given its own copy, stale");
        let (status, body) = call(&mut svc, "/cached/user", "token caller-b").await;
        assert_eq!(status, 429, "b had no copy of its own: {body}");
        assert!(body.contains("API rate limit exceeded"), "GitHub's own refusal: {body}");
        assert_eq!(seen.lock().unwrap().len(), 3);
    }
}

/// A hub whose GraphQL copies are fresh for one second only, in front of a fresh fake GitHub.
async fn start_with_short_ttl() -> Running {
    let (upstream, seen, rates) = fake_github().await;
    bind_on(format!("http://{upstream}"), seen, rates, |o| {
        o.cache.graphql_ttl = Duration::from_secs(1);
    })
    .await
}

/// The `X-Cake-Stale` of a (lowercased) head, when it has one.
fn stale_of(head: &str) -> Option<u64> {
    head.lines().find_map(|l| l.strip_prefix("x-cake-stale:")).map(|v| v.trim().parse().unwrap())
}

#[test]
fn the_graphql_ttl_is_five_minutes_and_a_copy_may_serve_stale_for_a_day() {
    let o = CacheOptions::default();
    assert_eq!(o.graphql_ttl, Duration::from_secs(300));
    assert_eq!(o.stale_max, Duration::from_secs(24 * 3600));
}

#[tokio::test]
async fn a_background_get_github_refuses_for_its_rate_limit_is_given_the_kept_copy_stale() {
    for code in [429, 403] {
        let hub = start().await;
        let path = "/cached/repos/o/r/pulls/7";
        let (status, _, kept) = on_socket(&hub.socket, "GET", path, &[], "").await;
        assert_eq!(status, 200);
        let fetched = now();

        hub.rates.set("limited", code, 0);
        let (status, head, body) = on_socket(&hub.socket, "GET", path, &[], "").await;
        assert_eq!((status, body.as_str()), (200, kept.as_str()), "{code}: {head}");
        let at = stale_of(&head).unwrap_or_else(|| panic!("{code}: no x-cake-stale: {head}"));
        assert!(at <= now() && at + 5 >= fetched, "{code}: {head}");
        assert!(head.contains("\r\nx-cake-stale-reason: rate-limited\r\n"), "{code}: {head}");
        assert!(head.contains("\r\netag: \"v1\"\r\n"), "the copy's own ETag: {head}");
        assert!(head.contains("\r\nwarning: 110 - \"response is stale\"\r\n"), "{code}: {head}");
        assert_eq!(hub.sent(), 2, "{code}: it was asked, and refused");

        let logged = lines(&hub.log);
        assert_eq!(logged.last().unwrap()["cache"], "stale:rate-limited", "{code}");
        let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
        let t: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(t["stale"]["rate-limited"], 1, "{code}: {t}");
    }
}

#[tokio::test]
async fn a_background_read_at_the_reserve_is_given_the_kept_copy_and_never_sent() {
    let hub = start().await;
    let reset = now() + 600;
    hub.rates.set("core", 1500, reset);
    let path = "/cached/repos/o/r/pulls/7";
    let (status, _, kept) = on_socket(&hub.socket, "GET", path, &[], "").await;
    assert_eq!(status, 200);

    let (status, head, body) = on_socket(&hub.socket, "GET", path, &[], "").await;
    assert_eq!((status, body.as_str()), (200, kept.as_str()), "{head}");
    assert!(stale_of(&head).is_some(), "{head}");
    assert!(head.contains("\r\nx-cake-stale-reason: reserve\r\n"), "{head}");
    assert_eq!(hub.sent(), 1, "GitHub never saw it");

    // with no copy, the reserve's 429 as before
    let (status, _, body) = on_socket(&hub.socket, "GET", "/cached/repos/o/r/pulls/8", &[], "").await;
    assert_eq!(status, 429);
    assert!(body.contains(r#""refused":"reserve""#), "{body}");
    assert_eq!(hub.sent(), 1);

    let (_, _, body) = on_tcp(hub.tcp, "GET", "/_cake/spend", &[], "").await;
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["stale"]["reserve"], 1, "{t}");
    assert_eq!(t["refused"], 1, "{t}");
}

#[tokio::test]
async fn a_background_graphql_query_is_given_its_kept_copy_at_the_reserve_or_a_rate_limit() {
    let hub = start_with_short_ttl().await;
    let q = r#"{"query":"query Viewer { viewer { login } }","variables":{"n":1}}"#;
    let bg = [("X-Cake-Caller", "fleet-watch")];
    let (status, _, kept) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!(status, 200);

    // past its TTL, GitHub refuses it for its rate limit: the copy, stale
    tokio::time::sleep(Duration::from_millis(1100)).await;
    hub.rates.set("limited", 429, 0);
    let (status, head, body) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, body.as_str()), (200, kept.as_str()), "{head}");
    assert!(head.contains("\r\nx-cake-stale-reason: rate-limited\r\n"), "{head}");
    assert_eq!(hub.sent(), 2);

    // GitHub is back, but another query's answer leaves the graphql pool at the reserve: the
    // copy, never sent
    hub.rates.0.lock().unwrap().remove("limited");
    hub.rates.set("graphql", 1500, now() + 600);
    let other = r#"{"query":"query Other { viewer { id } }"}"#;
    assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &bg, other).await.0, 200);
    assert_eq!(hub.sent(), 3);
    let (status, head, body) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, body.as_str()), (200, kept.as_str()), "{head}");
    assert!(head.contains("\r\nx-cake-stale-reason: reserve\r\n"), "{head}");
    assert_eq!(hub.sent(), 3, "GitHub never saw it");

    let logged = lines(&hub.log);
    let stale: Vec<&str> = logged.iter().filter_map(|l| l["cache"].as_str()).filter(|c| c.starts_with("stale")).collect();
    assert_eq!(stale, ["stale:rate-limited", "stale:reserve"]);
    assert!(logged.iter().any(|l| l["cache"] == "stale:reserve" && l["op"] == "Viewer"), "{logged:?}");
}

#[tokio::test]
async fn a_graphql_rate_limit_inside_a_200_is_given_the_kept_copy_and_never_kept() {
    let hub = start_with_short_ttl().await;
    let q = r#"{"query":"query Viewer { viewer { login } }"}"#;
    let bg = [("X-Cake-Caller", "fleet-watch")];
    let (status, _, kept) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!(status, 200);

    // past its TTL, GitHub answers 200 with errors[].type RATE_LIMITED: the copy, stale
    tokio::time::sleep(Duration::from_millis(1100)).await;
    hub.rates.set("limited", 200, 0);
    let (status, head, body) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, body.as_str()), (200, kept.as_str()), "{head}");
    assert!(head.contains("\r\nx-cake-stale-reason: rate-limited\r\n"), "{head}");
    assert_eq!(hub.sent(), 2);
    // and again: the refusal was not kept over the good copy
    let (status, head, body) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, body.as_str()), (200, kept.as_str()), "{head}");
    assert_eq!(hub.sent(), 3);

    // with no copy, GitHub's 200 comes through unchanged
    let other = r#"{"query":"query Other { viewer { id } }"}"#;
    let (status, head, body) = on_tcp(hub.tcp, "POST", "/graphql", &bg, other).await;
    assert_eq!(status, 200);
    assert!(body.contains("RATE_LIMITED") && stale_of(&head).is_none(), "{head}{body}");

    // GitHub is back: an answer without errors passes through read-ahead whole, and is kept
    hub.rates.0.lock().unwrap().remove("limited");
    let (status, head, fresh) = on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await;
    assert_eq!((status, fresh.as_str()), (200, kept.as_str()), "{head}");
    assert!(stale_of(&head).is_none(), "{head}");
    assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &bg, q).await.2, kept);
    assert_eq!(hub.sent(), 5, "the last was a hit");

    let logged = lines(&hub.log);
    let stale: Vec<&str> = logged.iter().filter_map(|l| l["cache"].as_str()).filter(|c| c.starts_with("stale")).collect();
    assert_eq!(stale, ["stale:rate-limited", "stale:rate-limited"]);
}

#[tokio::test]
async fn a_key_run_during_a_rate_limit_gets_githubs_refusal() {
    let hub = start().await;
    let land = [("X-Cake-Caller", "cake-land"), KEY_RUN];
    let path = "/cached/repos/o/r/pulls/7";
    assert_eq!(on_tcp(hub.tcp, "GET", path, &land, "").await.0, 200);
    hub.rates.set("limited", 429, 0);
    let (status, head, _) = on_tcp(hub.tcp, "GET", path, &land, "").await;
    assert_eq!(status, 429, "{head}");
    assert!(stale_of(&head).is_none(), "{head}");
    assert_eq!(hub.sent(), 2);
}

#[tokio::test]
async fn a_write_is_never_given_a_stale_copy() {
    let hub = start().await;
    let path = "/cached/repos/o/r/pulls/7";
    assert_eq!(on_socket(&hub.socket, "GET", path, &[], "").await.0, 200);
    let bg = [("X-Cake-Caller", "fleet-watch")];
    let m = r#"{"query":"mutation Star { addStar(input: {starrableId: \"x\"}) { clientMutationId } }"}"#;
    assert_eq!(on_tcp(hub.tcp, "POST", "/graphql", &bg, m).await.0, 200);

    hub.rates.set("limited", 429, 0);
    for (method, body) in [("PATCH", r#"{"title":"t"}"#), ("POST", r#"{"body":"b"}"#)] {
        let (status, head, _) = on_socket(&hub.socket, method, path, &[], body).await;
        assert_eq!(status, 429, "{method}: {head}");
        assert!(stale_of(&head).is_none(), "{method}: {head}");
    }
    let (status, head, _) = on_tcp(hub.tcp, "POST", "/graphql", &bg, m).await;
    assert_eq!(status, 429, "{head}");
    assert!(stale_of(&head).is_none(), "{head}");
    assert_eq!(hub.sent(), 5, "every write went to GitHub");
}

#[tokio::test]
async fn with_no_kept_copy_githubs_rate_limit_refusal_comes_through_unchanged() {
    let hub = start().await;
    hub.rates.set("limited", 429, 0);
    let (status, head, body) = on_socket(&hub.socket, "GET", "/cached/repos/o/r/pulls/9", &[], "").await;
    assert_eq!(status, 429, "{head}");
    assert!(stale_of(&head).is_none(), "{head}");
    assert_eq!(retry_after(&head), 1);
    assert_eq!(body, r#"{"message":"API rate limit exceeded"}"#);
    assert_eq!(lines(&hub.log).last().unwrap().get("cache"), None);
}

#[tokio::test]
async fn a_gated_owner_gets_a_pull_request_opened_and_no_other_write_is_sent() {
    let (upstream, seen, rates) = fake_github().await;
    let hub = bind_on(format!("http://{upstream}"), seen, rates, |o| {
        o.gated = vec!["bounded-systems".to_string()];
    })
    .await;
    // a merge, a settings change, a ref written through the API, an org call: each refused
    // with a 403 by the hub, on the socket and on TCP, and never sent
    for (m, p) in [
        ("PUT", "/repos/bounded-systems/site/pulls/7/merge"),
        ("PATCH", "/repos/bounded-systems/site"),
        ("POST", "/repos/bounded-systems/site/git/refs"),
        ("POST", "/orgs/bounded-systems/repos"),
    ] {
        let (status, _, body) = on_socket(&hub.socket, m, p, &[], "{}").await;
        assert_eq!(status, 403, "{m} {p}: {body}");
        assert!(body.contains("nothing was sent"), "{body}");
        let (status, _, _) = on_tcp(hub.tcp, m, p, &[("X-Cake-Hub-Key", hub.tcp.key)], "{}").await;
        assert_eq!(status, 403, "{m} {p} on TCP");
    }
    assert_eq!(hub.seen.lock().unwrap().len(), 0, "no refused write reached GitHub");
    let logged = lines(&hub.log);
    assert_eq!(
        logged.iter().filter(|l| l["status"] == 403 && l["from"] == "hub" && l["refused"] == "gate").count(),
        8,
        "{logged:?}"
    );
    // opening a pull request, a read, and another owner's merge go on
    let sent = |n: usize| assert_eq!(hub.seen.lock().unwrap().len(), n);
    let (status, _, _) = on_socket(&hub.socket, "POST", "/repos/bounded-systems/site/pulls", &[], "{}").await;
    assert_ne!(status, 403);
    sent(1);
    on_socket(&hub.socket, "GET", "/repos/bounded-systems/site", &[], "").await;
    sent(2);
    let (status, _, _) = on_socket(&hub.socket, "PUT", "/repos/bdelanghe/cake/pulls/7/merge", &[], "{}").await;
    assert_ne!(status, 403);
    sent(3);
}
