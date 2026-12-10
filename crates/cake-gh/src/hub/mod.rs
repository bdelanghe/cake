//! `cake hub proxy`: one network proxy between every GitHub caller and api.github.com.
//!
//! It names the caller, keeps the last of each of GitHub's hourly pools for key runs, refuses a
//! caller that is looping, answers repeat reads from a cache (a GET revalidated with its ETag, a
//! background GraphQL query for a few seconds), logs what each call spent, and passes the call
//! on.
//!
//! gh reaches it through its `http_unix_socket` setting: over the socket gh speaks plain
//! HTTP/1.1 (no TLS) with `Host: api.github.com`, its own `Authorization`, and
//! `Connection: close`. Anything that takes an API base URL can use the loopback TCP listener
//! instead, and names itself with `X-Cake-Caller`.
//!
//! The handling is a Tower stack, `caller → Who → Budget → Cache → Spend → Forward → upstream`, over
//! `http::Request` and `http::Response` with an [`http_body_util`] boxed body, and no cake type
//! in the layer signatures, so the same layers can mount in another Tower proxy.

mod budget;
mod cache;
mod forward;
pub mod lease;
mod spend;
mod who;

use std::ffi::OsString;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use bytes::Bytes;
use http::header::{CONTENT_TYPE, HeaderValue};
use http::{Request, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::net::{TcpListener, UnixListener};
use tower_layer::Layer;
use tower_service::Service;

pub use budget::{
    Budget, BudgetLayer, LOOP_LIMIT, LOOP_WINDOW, Limits, RATE_LIMIT_PATH, loop_key, pool_of, rate_limit_pools,
    reserve_message, resource_of,
};
pub use cache::{
    CACHE_HEADER, Cache, CacheLayer, CacheOptions, CacheStore, GRAPHQL_TTL, REVALIDATED, Revalidating, TTL_HIT,
    is_query,
};
pub use forward::{Forward, strip_hop_by_hop};
pub use lease::default_leases;
pub use spend::{Book, Entry, Rate, SPEND_PATH, Spend, SpendLayer, graphql_operation, named_operation, rate, totals};
pub use who::{CALLER_HEADER, Caller, KIND_HEADER, Peer, Who, WhoLayer, kind, process_name};

/// Where the hub forwards to unless told otherwise.
pub const GITHUB: &str = "https://api.github.com";

/// Any error a body or a layer may carry.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The one body type through the stack, both ways: streamed, never buffered (Spend reads a small
/// GraphQL request whole, and hands the same bytes on).
pub type Body = UnsyncBoxBody<Bytes, BoxError>;

/// The future a layer answers with.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// A body of these bytes.
pub fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into()).map_err(|never| match never {}).boxed_unsync()
}

/// An answer the hub writes itself: `status`, with `text` as a plain-text body.
pub fn plain(status: StatusCode, text: impl Into<String>) -> Response<Body> {
    let mut r = Response::new(full(text.into()));
    *r.status_mut() = status;
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    r
}

/// A 200 answer with `v` as its JSON body.
pub fn json_response(v: &serde_json::Value) -> Response<Body> {
    let mut r = Response::new(full(format!("{v}\n")));
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

/// Now, Unix seconds.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The hub's stack: Who, then Budget, then Cache, then Spend, then Forward.
pub type Stack = Who<Budget<Cache<Spend<Forward>>>>;

/// Build the stack over `forward`, logging calls and refusals into `book`, keeping the reserve
/// with `limits`, finding key-run leases in `leases`, and keeping answers with `cache`.
pub fn stack(forward: Forward, book: Arc<Book>, limits: Arc<Limits>, leases: Option<PathBuf>, cache: CacheLayer) -> Stack {
    let spend = SpendLayer::new(book.clone()).layer(forward);
    WhoLayer::new(leases).layer(BudgetLayer::new(limits, book).layer(cache.layer(spend)))
}

/// The default socket: `$XDG_STATE_HOME/cake-hub/github.sock`, else
/// `$HOME/.local/state/cake-hub/github.sock`. Empty variables count as unset.
pub fn default_socket(xdg_state_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let set = |v: Option<OsString>| v.filter(|v| !v.is_empty()).map(PathBuf::from);
    let state = set(xdg_state_home).or_else(|| set(home).map(|h| h.join(".local/state")))?;
    Some(state.join("cake-hub/github.sock"))
}

/// The default log, beside the socket: `spend.jsonl`.
pub fn default_log(socket: &Path) -> PathBuf {
    socket.with_file_name("spend.jsonl")
}

/// The hub's token, read once at start: `GH_TOKEN`, else `gh auth token`. Never printed.
pub fn token() -> Result<String> {
    if let Some(t) = std::env::var("GH_TOKEN").ok().map(|t| t.trim().to_string()) {
        if !t.is_empty() {
            return Ok(t);
        }
    }
    let o = std::process::Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .output()
        .context("running `gh auth token`")?;
    let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if !o.status.success() || t.is_empty() {
        bail!("no GitHub token for the hub: set GH_TOKEN, or sign in with `gh auth login`");
    }
    Ok(t)
}

/// What the hub listens on and where it sends. Not `Debug`: it holds the token.
#[derive(Clone)]
pub struct Options {
    /// the unix socket gh's `http_unix_socket` points at
    pub socket: Option<PathBuf>,
    /// a loopback TCP address (`127.0.0.1:0` picks a free port)
    pub listen: Option<SocketAddr>,
    /// [`GITHUB`], or a plain-http fake in tests
    pub upstream: String,
    pub token: Option<String>,
    /// the JSONL spend log; none keeps the totals in memory only
    pub log: Option<PathBuf>,
    /// the key-run lease directory ([`lease`]); none makes every socket caller background
    pub leases: Option<PathBuf>,
    /// how many times a minute a background caller may send one request ([`LOOP_LIMIT`]); 0
    /// never refuses a loop
    pub loop_limit: usize,
    /// a program and its first arguments, run with a pool's name, remaining and reset when the
    /// pool first reaches its reserve in a window
    pub on_reserve: Option<Vec<String>>,
    /// what the cache keeps, if anything ([`CacheOptions::off`] for `--no-cache`)
    pub cache: CacheOptions,
}

/// A hub with its listeners bound, not yet serving.
pub struct Hub {
    unix: Option<(UnixListener, PathBuf)>,
    tcp: Option<TcpListener>,
    log: Option<PathBuf>,
    leases: Option<PathBuf>,
    loop_limit: usize,
    on_reserve: Option<Vec<String>>,
    cache: CacheOptions,
    stack: Stack,
}

/// Bind the socket at `p`, readable and writable by this user only. A socket file left by a
/// hub that is gone is replaced; one that a live hub answers on is an error.
fn bind_socket(p: &Path) -> Result<UnixListener> {
    if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(d)
            .with_context(|| format!("making {}", d.display()))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(p) {
        if !meta.file_type().is_socket() {
            bail!("{} is there and is not a socket; not replacing it", p.display());
        }
        if std::os::unix::net::UnixStream::connect(p).is_ok() {
            bail!("{} is already served by another hub", p.display());
        }
        std::fs::remove_file(p).with_context(|| format!("removing the old socket {}", p.display()))?;
    }
    let l = UnixListener::bind(p).with_context(|| format!("binding {}", p.display()))?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

impl Hub {
    /// Bind what `o` names. Must run inside a tokio runtime.
    pub async fn bind(o: Options) -> Result<Hub> {
        let forward = Forward::new(&o.upstream, o.token.as_deref())?;
        let book = Book::open(o.log.as_deref()).with_context(|| match &o.log {
            Some(p) => format!("opening the spend log {}", p.display()),
            None => "opening the spend log".into(),
        })?;
        let unix = match &o.socket {
            Some(p) => Some((bind_socket(p)?, p.clone())),
            None => None,
        };
        let tcp = match o.listen {
            Some(a) if !a.ip().is_loopback() => {
                bail!("--listen {a} is not a loopback address; the hub answers this machine only")
            }
            Some(a) => Some(TcpListener::bind(a).await.with_context(|| format!("binding {a}"))?),
            None => None,
        };
        if unix.is_none() && tcp.is_none() {
            bail!("the hub has nothing to listen on: give it a socket or a loopback address");
        }
        let limits = Arc::new(Limits::new(o.loop_limit, o.on_reserve.clone()));
        let book = Arc::new(book);
        // kept per the token Forward sends under, by a keyed hash of it
        let cache = CacheLayer::new(Arc::new(CacheStore::new(o.cache)), book.clone(), o.token.as_deref());
        Ok(Hub {
            unix,
            tcp,
            log: o.log,
            leases: o.leases.clone(),
            loop_limit: o.loop_limit,
            on_reserve: o.on_reserve,
            cache: o.cache,
            stack: stack(forward, book, limits, o.leases, cache),
        })
    }

    /// The socket's path, when there is one.
    pub fn socket(&self) -> Option<&Path> {
        self.unix.as_ref().map(|(_, p)| p.as_path())
    }

    /// The TCP listener's address (with the port it was given), when there is one.
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp.as_ref().and_then(|l| l.local_addr().ok())
    }

    /// One line: what the hub serves, where it sends, where it logs.
    pub fn describe(&self, upstream: &str) -> String {
        let mut on = vec![];
        if let Some(p) = self.socket() {
            on.push(p.display().to_string());
        }
        if let Some(a) = self.tcp_addr() {
            on.push(format!("http://{a}"));
        }
        let log = self
            .log
            .as_ref()
            .map_or("nowhere (memory only)".to_string(), |p| p.display().to_string());
        let key_runs = match &self.leases {
            Some(d) => format!("a lease in {} or, on TCP, {KIND_HEADER}: key-run", d.display()),
            None => format!("on TCP, {KIND_HEADER}: key-run"),
        };
        let loops = match self.loop_limit {
            0 => "loops are not refused".to_string(),
            n => format!("one request sent more than {n} times a minute is refused as a loop"),
        };
        let event = match &self.on_reserve {
            Some(c) => format!("; at a reserve it runs {}", c.join(" ")),
            None => String::new(),
        };
        let cache = match (self.cache.on, self.cache.graphql_ttl.as_secs()) {
            (false, _) => "Nothing is cached.".to_string(),
            (true, 0) => "A repeat GET is revalidated with its ETag; GraphQL is not cached.".to_string(),
            (true, s) => format!(
                "A repeat GET is revalidated with its ETag, and a background caller's GraphQL query is answered from a {s}-second cache."
            ),
        };
        format!(
            "cake hub proxy: serving {}; forwarding to {upstream}; logging to {log}; {SPEND_PATH} has the last hour's totals. Background callers are refused at each pool's reserve (key runs: {key_runs}), and {loops}{event}. {cache}",
            on.join(" and ")
        )
    }

    /// Serve until the process ends.
    pub async fn run(self) {
        let mut tasks = vec![];
        if let Some((l, _)) = self.unix {
            tasks.push(tokio::spawn(accept_unix(l, self.stack.clone())));
        }
        if let Some(l) = self.tcp {
            tasks.push(tokio::spawn(accept_tcp(l, self.stack.clone())));
        }
        for t in tasks {
            let _ = t.await;
        }
    }
}

/// Bind, call `ready` with the bound hub (to say where it listens), and serve until the process
/// ends, on a runtime of its own.
pub fn serve(o: Options, ready: impl FnOnce(&Hub)) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let hub = Hub::bind(o).await?;
        ready(&hub);
        hub.run().await;
        Ok::<(), anyhow::Error>(())
    })
}

/// One connection's way into the stack: puts the [`Peer`] on each request and boxes its body.
#[derive(Clone)]
struct Conn<S> {
    peer: Peer,
    inner: S,
}

impl<S> Service<Request<Incoming>> for Conn<S>
where
    S: Service<Request<Body>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Incoming>) -> S::Future {
        let (mut parts, body) = req.into_parts();
        parts.extensions.insert(self.peer.clone());
        let body = body.map_err(|e| Box::new(e) as BoxError).boxed_unsync();
        self.inner.call(Request::from_parts(parts, body))
    }
}

/// Serve one connection over HTTP/1.1. A caller that hangs up mid-answer is not an error of the
/// hub's.
async fn serve_connection<I>(io: I, peer: Peer, stack: Stack)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let svc = TowerToHyperService::new(Conn { peer, inner: stack });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(io), svc)
        .await;
}

/// Pause after a failed accept (out of file descriptors, say) instead of spinning.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

async fn accept_unix(l: UnixListener, stack: Stack) {
    loop {
        let stream = match l.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                eprintln!("cake hub: accept on the socket failed: {e}");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        let pid = stream.peer_cred().ok().and_then(|c| c.pid());
        tokio::spawn(serve_connection(stream, Peer::Socket { pid }, stack.clone()));
    }
}

async fn accept_tcp(l: TcpListener, stack: Stack) {
    loop {
        let (stream, addr) = match l.accept().await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("cake hub: accept on TCP failed: {e}");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        tokio::spawn(serve_connection(stream, Peer::Tcp(addr), stack.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_lives_under_the_state_home() {
        let s = |x: &str, h: &str| default_socket(Some(x.into()), Some(h.into()));
        assert_eq!(s("/st", "/home/u"), Some(PathBuf::from("/st/cake-hub/github.sock")));
        assert_eq!(s("", "/home/u"), Some(PathBuf::from("/home/u/.local/state/cake-hub/github.sock")));
        assert_eq!(
            default_socket(None, Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.local/state/cake-hub/github.sock"))
        );
        assert_eq!(default_socket(None, None), None);
        assert_eq!(
            default_log(Path::new("/st/cake-hub/github.sock")),
            PathBuf::from("/st/cake-hub/spend.jsonl")
        );
    }
}
