//! `cake hub proxy`: one network proxy between every GitHub caller and api.github.com.
//!
//! It names the caller, keeps the last of each of GitHub's hourly pools for key runs, refuses a
//! caller that is looping, answers repeat reads from a cache (a GET revalidated with its ETag, a
//! background GraphQL query for a few minutes, and a background read's last good answer, stale,
//! in place of a refusal), logs what each call spent, and passes the call on.
//!
//! gh reaches it through its `http_unix_socket` setting: over the socket gh speaks plain
//! HTTP/1.1 (no TLS) with `Host: api.github.com`, its own `Authorization`, and
//! `Connection: close`. Anything that takes an API base URL can use the loopback TCP listener
//! instead, and names itself with `X-Cake-Caller`.
//!
//! Who may call: the socket is this user's alone (a 0600 file in a 0700 directory, and the
//! kernel's peer uid must be this user's). A TCP caller must send the hub's key, a random value
//! written 0600 beside the socket at each start, in `X-Cake-Hub-Key`, with a Host that names this
//! machine; a request a browser sent (`Origin`, `Sec-Fetch-Site`) is refused on either listener.
//! The key is never forwarded. That check runs on each connection before the stack, so every
//! layer (Who reading `X-Cake-Caller-Kind` among them) sees only requests it let in. This keeps
//! out other users only: any process of this user's uid, sandboxed or not, can read the key file
//! and open the socket, and so acts on GitHub as the owner.
//!
//! The handling is a Tower stack, `caller → Who → Pool → Budget → Cache → Pace → Spend → Forward
//! → upstream` (Pool sends a background read of a configured owner under that owner's GitHub
//! App installation token, a budget apart from the user's; Pace keeps each token under GitHub's
//! secondary limits and holds writes while the primary budget is out), over
//! `http::Request` and `http::Response` with an [`http_body_util`] boxed body, and no cake type
//! in the layer signatures, so the same layers can mount in another Tower proxy.

mod budget;
mod cache;
mod forward;
pub mod gate;
pub mod gh_config;
pub mod lease;
mod pace;
mod pool;
mod spend;
mod who;

use std::convert::Infallible;
use std::ffi::OsString;
use std::future::Future;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use bytes::Bytes;
use http::header::{CONTENT_TYPE, HeaderValue, USER_AGENT};
use http::{Request, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::{TcpListener, UnixListener};
use tower_layer::Layer;
use tower_service::Service;

pub use budget::{
    Budget, BudgetLayer, LOOP_LIMIT, LOOP_WINDOW, Limits, RATE_LIMIT_PATH, loop_key, pool_of, rate_limit_pools,
    reserve_message, resource_of,
};
pub use cache::{
    CACHE_HEADER, Cache, CacheLayer, CacheOptions, CacheStore, GRAPHQL_TTL, REVALIDATED, Revalidating, STALE_HEADER,
    STALE_MAX, STALE_REASON_HEADER, TTL_HIT, TokenId, is_query,
};
pub use forward::{Forward, UPLOADS, is_local, strip_hop_by_hop};
pub use lease::default_leases;
pub use pace::{
    GRAPHQL_POINTS, Lanes, Limited, Pace, PaceLayer, PaceOptions, READ_WAIT_MAX, READS, REST_POINTS, Reserved,
    SECONDARY_HOLD, limited, may_write,
};
pub use pool::{MINT_EVERY, POOL_HEADER, PoolCommands, PoolLayer, Pooled, is_token, path_owner};
pub use gate::Gate;
pub use spend::{Book, Entry, Rate, SPEND_PATH, Spend, SpendLayer, graphql_operation, named_operation, rate, totals};
pub use who::{CALLER_HEADER, Caller, KEY_HEADER, KIND_HEADER, Peer, Who, WhoLayer, admit, kind, process_name};

/// Where the hub forwards to unless told otherwise.
pub const GITHUB: &str = "https://api.github.com";

/// How long an exchange with the upstream may stay quiet: an answer's head that has not come this
/// long after the request's last byte went is a 504 (a long upload that keeps moving is never cut
/// off), and an answer's body that sends nothing for this long is cut off.
pub const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a caller may take to send a request's head before the hub hangs up.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Any error a body or a layer may carry.
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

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

/// Marks an answer the hub made itself (a refusal, a 502, a 504), on the response's extensions,
/// so Spend logs it as the hub's and not the upstream's. Never sent on the wire.
#[derive(Debug, Clone, Copy)]
pub struct ByHub;

/// The hub's own answer: [`plain`], marked [`ByHub`].
pub fn refuse(status: StatusCode, text: impl Into<String>) -> Response<Body> {
    let mut r = plain(status, text);
    r.extensions_mut().insert(ByHub);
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

/// The hub's stack: Who, then Pool, then Budget, then Cache, then Pace, then Spend, then Forward.
pub type Stack = Who<Pooled<Budget<Cache<Pace<Spend<Forward>>>>>>;

/// Build the stack over `forward`, logging calls and refusals into `book`, keeping the reserve
/// with `limits`, finding key-run leases in `leases`, keeping answers with `cache`, and pacing
/// writes as `pace` says. No App read pool.
pub fn stack(
    forward: Forward,
    book: Arc<Book>,
    limits: Arc<Limits>,
    leases: Option<PathBuf>,
    cache: CacheLayer,
    pace: PaceOptions,
) -> Stack {
    stack_with_pools(forward, book, limits, leases, cache, pace, PoolCommands::new())
}

/// [`stack`], with a GitHub App read pool for each owner in `pools` (none when it is empty).
pub fn stack_with_pools(
    forward: Forward,
    book: Arc<Book>,
    limits: Arc<Limits>,
    leases: Option<PathBuf>,
    cache: CacheLayer,
    pace: PaceOptions,
    pools: PoolCommands,
) -> Stack {
    let pools = PoolLayer::new(pools, &book);
    let budget = BudgetLayer::new(limits, book.clone());
    layered(forward, book, pools, budget, leases, cache, pace)
}

/// Who, `pools`, `budget`, `cache`, Pace, then Spend into `book`, over `forward`.
fn layered(
    forward: Forward,
    book: Arc<Book>,
    pools: PoolLayer,
    budget: BudgetLayer,
    leases: Option<PathBuf>,
    cache: CacheLayer,
    pace: PaceOptions,
) -> Stack {
    let spend = SpendLayer::new(book).layer(forward);
    let paced = PaceLayer::new(pace).layer(spend);
    WhoLayer::new(leases).layer(pools.layer(budget.layer(cache.layer(paced))))
}

/// The same stack for a proxy that fronts many callers, each with a token of its own (galaxy's
/// http-proxy mounts it): Forward passes each request's own `Authorization` to `upstream` and
/// the hub holds no token ([`Forward::passthrough`]), and the cache in `store` keeps every answer
/// under a keyed hash of the token that fetched it ([`CacheLayer::per_caller`]). The two come
/// only together, so no caller is ever given an answer another caller's token fetched. The
/// Budget keeps each token's pools and loop counts apart under the same hash
/// ([`BudgetLayer::per_caller`]), so one token at its reserve never refuses another's request,
/// and `/_cake/spend` shows each caller only the calls made under its own token. Pace keeps each
/// token's queue apart under the same hash, with the default [`PaceOptions`].
pub fn passthrough_stack(
    upstream: &str,
    book: Arc<Book>,
    limits: Arc<Limits>,
    leases: Option<PathBuf>,
    store: Arc<CacheStore>,
) -> Result<Stack> {
    passthrough_stack_with_pools(upstream, book, limits, leases, store, PoolCommands::new())
}

/// [`passthrough_stack`], with a GitHub App read pool for each owner in `pools`. A pool's reads
/// are kept under the pool's own identity, apart from every caller's token; but any background
/// caller's read of a pool's owner goes under that pool, so mount pools only where every caller
/// may read what the App installation can.
pub fn passthrough_stack_with_pools(
    upstream: &str,
    book: Arc<Book>,
    limits: Arc<Limits>,
    leases: Option<PathBuf>,
    store: Arc<CacheStore>,
    pools: PoolCommands,
) -> Result<Stack> {
    let forward = Forward::passthrough(upstream)?;
    Ok(passthrough_over(forward, book, limits, leases, store, PaceOptions::default(), pools))
}

/// [`passthrough_stack_with_pools`] over a [`Forward::passthrough`] already made (`cake hub
/// proxy --passthrough` gives it the upstream timeout first), paced by `pace`.
fn passthrough_over(
    forward: Forward,
    book: Arc<Book>,
    limits: Arc<Limits>,
    leases: Option<PathBuf>,
    store: Arc<CacheStore>,
    pace: PaceOptions,
    pools: PoolCommands,
) -> Stack {
    debug_assert!(forward.passes_caller_token());
    let pools = PoolLayer::new(pools, &book);
    let budget = BudgetLayer::per_caller(limits, book.clone(), store.clone());
    let cache = CacheLayer::per_caller(store, book.clone());
    layered(forward, book, pools, budget, leases, cache, pace)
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

/// The default key file for TCP callers, beside the socket: `hub.key`.
pub fn default_key(socket: &Path) -> PathBuf {
    socket.with_file_name("hub.key")
}

/// The directory `p` is in, when it names one.
fn dir_of(p: &Path) -> Option<&Path> {
    p.parent().filter(|d| !d.as_os_str().is_empty())
}

/// This process's real uid.
fn my_uid() -> u32 {
    // SAFETY: getuid takes no arguments, cannot fail, and touches no memory of ours.
    unsafe { libc::getuid() }
}

/// Whom a socket connection is let in as, from what the kernel said of its peer (`(uid, pid)`,
/// or an error when it could not say): only this user `me`, as [`Peer::Socket`] with that pid;
/// nobody when the uid is another's or the kernel could not say.
fn let_in(cred: &std::io::Result<(u32, Option<i32>)>, me: u32) -> Option<Peer> {
    match cred {
        Ok((uid, pid)) if *uid == me => Some(Peer::Socket { pid: *pid }),
        _ => None,
    }
}

/// Make `d` (and any missing parent) with mode 0700, and refuse it unless it is a directory of
/// this user's that group and others cannot enter, under directories no other user can swap it
/// out of ([`safe_parents`]). An existing directory is never loosened or taken over: one that is
/// wrong is an error to fix by hand.
fn private_dir(d: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    check_private_dir(d)
}

/// The check [`private_dir`] makes, alone: `d`, which must exist, is a directory of this user's
/// that group and others cannot enter. Reads only, so a dry run can refuse what a write would.
fn check_private_dir(d: &Path) -> std::io::Result<()> {
    let meta = std::fs::metadata(d)?;
    let why = if !meta.is_dir() {
        "is not a directory"
    } else if meta.uid() != my_uid() {
        "belongs to another user"
    } else if meta.mode() & 0o077 != 0 {
        "is open to group or others (chmod 700 it)"
    } else {
        return safe_parents(d);
    };
    Err(std::io::Error::other(format!(
        "{} {why}: the hub keeps its socket, key and log only in a directory of this user's alone",
        d.display()
    )))
}

/// Refuse `d` when another user could rename it away and put their own in its place: every
/// directory above it (as named, and as it really is once links are followed) that group or
/// others may write to must be sticky and belong to this user or root, as /tmp is. One that is
/// not is refused, never changed.
fn safe_parents(d: &Path) -> std::io::Result<()> {
    let real = std::fs::canonicalize(d)?;
    for a in d.ancestors().skip(1).chain(real.ancestors().skip(1)) {
        if a.as_os_str().is_empty() {
            continue;
        }
        let meta = std::fs::metadata(a)?;
        let open = meta.mode() & 0o022 != 0;
        let sticky = meta.mode() & 0o1000 != 0 && (meta.uid() == my_uid() || meta.uid() == 0);
        if open && !sticky {
            return Err(std::io::Error::other(format!(
                "{} may be written by group or others and is not a sticky directory of this user's or root's, so another user could swap {} out: the hub keeps its socket, key and log only under directories no other user can change",
                a.display(),
                d.display()
            )));
        }
    }
    Ok(())
}

/// A fresh key for TCP callers: 32 bytes from the system's random source, as hex.
fn new_key() -> std::io::Result<String> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// `p` with `suffix` added to its file name.
fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Take the key file `p` for this hub alone, as long as the returned file stays open: an
/// exclusive lock on `<p>.lock` (made 0600, never opened through a link). A second hub that
/// would write the same key file (another socket in the same directory) is refused while the
/// first runs, so it can never replace the key the first one gave out.
fn claim_key(p: &Path) -> Result<std::fs::File> {
    let lock = with_suffix(p, ".lock");
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock)
        .with_context(|| format!("opening {}", lock.display()))?;
    // SAFETY: flock takes a descriptor `f` owns and keeps open, and flags; it touches no memory
    // of ours.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::WouldBlock {
            bail!(
                "{} is the key file of another hub, which is running (it holds {}): give this one a socket in another directory, or stop that one",
                p.display(),
                lock.display()
            );
        }
        return Err(e).with_context(|| format!("locking {}", lock.display()));
    }
    Ok(f)
}

/// Write `key` to `p`, readable and writable by this user only, replacing a key an earlier hub
/// left. It is written whole to `<p>.new` (made new, 0600, never opened through a link) and
/// renamed over `p`, so a caller reading `p` meanwhile sees the old key or the new one, never a
/// part; a link planted at `p` is replaced, not followed. Only the hub that holds
/// [`claim_key`]'s lock writes it, in a directory [`private_dir`] has already checked.
fn write_key(p: &Path, key: &str) -> std::io::Result<()> {
    let new = with_suffix(p, ".new");
    // a hub that stopped between making it and renaming it may have left one
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&new)?;
    f.write_all(key.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&new, p)
}

/// The hub's token, read once at start: `GH_TOKEN`, else the pinned gh's `auth token` (sealed:
/// gh's config comes from the account's home, read as the account, nothing from the caller's
/// environment). Never printed.
pub fn token() -> Result<String> {
    if let Some(t) = std::env::var("GH_TOKEN").ok().map(|t| t.trim().to_string()) {
        if !t.is_empty() {
            return Ok(t);
        }
    }
    let home = cake_core::pinned_tools::account_home()?;
    let o = cake_core::pinned_tools::sealed_gh(&home)?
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
    /// where the key TCP callers must send is written at start; needed with `listen`
    pub key: Option<PathBuf>,
    /// how long an exchange with the upstream may stay quiet ([`UPSTREAM_TIMEOUT`])
    pub upstream_timeout: Duration,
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
    /// how writes are paced ([`PaceOptions::default`]: a second apart, 80 a minute)
    pub pace: PaceOptions,
    /// serve [`passthrough_stack`]: each caller's own `Authorization` goes on, the hub holds no
    /// token (`token` must be none), and answers, pools and spend are kept per caller token
    pub passthrough: bool,
    /// GitHub App read pools: an owner, and the program (with its first arguments) that prints a
    /// read-only installation token for it when run with the owner. Empty: no pool, no change.
    pub pools: PoolCommands,
    /// owners and owner/repo names whose REST writes are kept to opening a pull request
    /// ([`gate`]; `cake hub proxy` passes those whose push policy rule has an `allow`). Empty: no
    /// gate, no change.
    pub gated: Vec<String>,
}

/// A hub with its listeners bound, not yet serving.
pub struct Hub {
    unix: Option<(UnixListener, PathBuf)>,
    tcp: Option<TcpListener>,
    log: Option<PathBuf>,
    /// the key file and the key in it, when there is a TCP listener
    key: Option<(PathBuf, Arc<str>)>,
    /// the lock on the key file ([`claim_key`]), held until the hub is dropped
    _claim: Option<std::fs::File>,
    book: Arc<Book>,
    leases: Option<PathBuf>,
    loop_limit: usize,
    on_reserve: Option<Vec<String>>,
    cache: CacheOptions,
    /// each caller's own token goes on ([`Options::passthrough`])
    passthrough: bool,
    /// the owners with a GitHub App read pool
    pools: Vec<String>,
    stack: Stack,
    /// the owner gate every request passes after it is let in ([`gate`])
    gate: Arc<Gate>,
}

/// Bind the socket at `p`, readable and writable by this user only, in a directory
/// [`private_dir`] has already checked. A socket file left by a hub that is gone is replaced;
/// one that a live hub answers on is an error.
fn bind_socket(p: &Path) -> Result<UnixListener> {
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
    pub async fn bind(mut o: Options) -> Result<Hub> {
        if let Some(a) = o.listen.filter(|a| !a.ip().is_loopback()) {
            bail!("--listen {a} is not a loopback address; the hub answers this machine only");
        }
        if o.passthrough && o.token.is_some() {
            bail!("a passthrough hub holds no token: each caller's own goes on");
        }
        // a relative path is made absolute first, so the directory checked below is the one
        // used (the current directory for a bare file name), and is never skipped
        for p in [&mut o.socket, &mut o.log, &mut o.key].into_iter().flatten() {
            *p = std::path::absolute(&*p).with_context(|| format!("resolving {}", p.display()))?;
        }
        let key_file = match (o.listen, &o.key) {
            (Some(a), None) => bail!("--listen {a} needs a key file, for the key TCP callers must send"),
            (Some(_), Some(k)) => Some(k.clone()),
            (None, _) => None,
        };
        // every directory the hub writes in is this user's alone, checked before anything opens
        for p in [o.socket.as_deref(), o.log.as_deref(), key_file.as_deref()].into_iter().flatten() {
            if let Some(d) = dir_of(p) {
                private_dir(d).with_context(|| format!("making {}", d.display()))?;
            }
        }
        // one hub to a key file, before anything else is opened or bound: a second hub is refused
        // while the first runs
        let claim = match &key_file {
            Some(p) => Some(claim_key(p)?),
            None => None,
        };
        let forward = if o.passthrough {
            Forward::passthrough(&o.upstream)?
        } else {
            Forward::new(&o.upstream, o.token.as_deref())?
        }
        .with_timeout(o.upstream_timeout);
        let book = Book::open(o.log.as_deref()).with_context(|| match &o.log {
            Some(p) => format!("opening the spend log {}", p.display()),
            None => "opening the spend log".into(),
        })?;
        let unix = match &o.socket {
            Some(p) => Some((bind_socket(p)?, p.clone())),
            None => None,
        };
        let tcp = match o.listen {
            Some(a) => Some(TcpListener::bind(a).await.with_context(|| format!("binding {a}"))?),
            None => None,
        };
        if unix.is_none() && tcp.is_none() {
            bail!("the hub has nothing to listen on: give it a socket or a loopback address");
        }
        let limits = Arc::new(Limits::new(o.loop_limit, o.on_reserve.clone()));
        // last, once both listeners are bound: a hub that failed to start never replaces the key
        // a running one gave out
        let key = match key_file {
            Some(p) => {
                let k = new_key().context("reading the system's random source")?;
                write_key(&p, &k).with_context(|| format!("writing the key file {}", p.display()))?;
                Some((p, Arc::from(k)))
            }
            None => None,
        };
        let book = Arc::new(book);
        let store = Arc::new(CacheStore::new(o.cache));
        let pools: Vec<String> = o.pools.iter().map(|(owner, _)| owner.clone()).collect();
        let stack = if o.passthrough {
            // answers, pools and spend kept per caller token
            passthrough_over(forward, book.clone(), limits, o.leases.clone(), store, o.pace, o.pools)
        } else {
            // kept per the token Forward sends under, by a keyed hash of it
            let cache = CacheLayer::new(store, book.clone(), o.token.as_deref());
            stack_with_pools(forward, book.clone(), limits, o.leases.clone(), cache, o.pace, o.pools)
        };
        Ok(Hub {
            unix,
            tcp,
            log: o.log,
            key,
            _claim: claim,
            book: book.clone(),
            leases: o.leases.clone(),
            loop_limit: o.loop_limit,
            on_reserve: o.on_reserve,
            cache: o.cache,
            passthrough: o.passthrough,
            pools,
            stack,
            gate: Arc::new(Gate::new(o.gated)),
        })
    }

    /// The file TCP callers read the key from, when there is a TCP listener.
    pub fn key_file(&self) -> Option<&Path> {
        self.key.as_ref().map(|(p, _)| p.as_path())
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
            match self.key_file() {
                Some(k) => on.push(format!("http://{a} (send {KEY_HEADER} with the key in {})", k.display())),
                None => on.push(format!("http://{a}")),
            }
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
        let forwarding = if self.passthrough {
            format!(
                "forwarding to {upstream} under each caller's own token (the hub holds none); answers, pools and spend are kept per caller token"
            )
        } else {
            format!("forwarding to {upstream}")
        };
        let pools = if self.pools.is_empty() {
            String::new()
        } else {
            format!(
                " Background reads of {} go under their GitHub App pools.",
                self.pools.join(", ")
            )
        };
        format!(
            "cake hub proxy: serving {}; {forwarding}; logging to {log}; {SPEND_PATH} has the last hour's totals. Beyond its guards (the key, the Host, no browsers), background callers are refused at each pool's reserve (key runs: {key_runs}), and {loops}{event}. {cache}{pools}",
            on.join(" and ")
        )
    }

    /// Serve until the process ends.
    pub async fn run(self) {
        let mut tasks = vec![];
        if let Some((l, _)) = self.unix {
            tasks.push(tokio::spawn(accept_unix(l, self.stack.clone(), self.book.clone(), self.gate.clone())));
        }
        if let Some(l) = self.tcp {
            let key = self.key.as_ref().map(|(_, k)| k.clone());
            tasks.push(tokio::spawn(accept_tcp(l, key, self.stack.clone(), self.book.clone(), self.gate.clone())));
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

/// One connection's way into the stack: lets each request in or refuses it ([`admit`]; a refusal
/// is logged as the hub's own answer), takes the key off it, puts the [`Peer`] on it and boxes
/// its body.
#[derive(Clone)]
struct Conn {
    peer: Peer,
    /// the key a TCP caller must send; none on the socket
    key: Option<Arc<str>>,
    book: Arc<Book>,
    inner: Stack,
    gate: Arc<Gate>,
}

impl Service<Request<Incoming>> for Conn {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<Response<Body>, Infallible>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Incoming>) -> Self::Future {
        let (mut parts, body) = req.into_parts();
        // the key is the hub's alone: off every request, on either listener, before anything
        // else reads it
        let sent = parts.headers.remove(KEY_HEADER);
        let admitted = admit(
            &self.peer,
            &parts.headers,
            sent.as_ref().map(HeaderValue::as_bytes),
            self.key.as_deref().map(str::as_bytes),
        );
        if let Err((status, why)) = admitted {
            // a TCP caller that was not let in has shown no key: it is named by its address
            // alone (never by a header it chose), and kept out of the totals
            let tcp = matches!(self.peer, Peer::Tcp(_));
            let (header, agent) = if tcp {
                (None, None)
            } else {
                (
                    parts.headers.get(CALLER_HEADER).and_then(|v| v.to_str().ok()),
                    parts.headers.get(USER_AGENT).and_then(|v| v.to_str().ok()),
                )
            };
            let caller = who::name(Some(&self.peer), header, agent, process_name);
            let entry = Entry {
                ts: now(),
                caller,
                method: parts.method.to_string(),
                path: parts.uri.path().to_string(),
                op: None,
                status: status.as_u16(),
                from: spend::BY_HUB,
                rate: Rate::default(),
                ms: 0,
                refused: None,
                cache: None,
                token: None,
            };
            if tcp {
                self.book.refused(entry);
            } else {
                self.book.record(entry);
            }
            return Box::pin(async move { Ok(refuse(status, why)) });
        }
        // a let-in caller's write to a gated owner: only a pull request is opened there
        if let Err((status, why)) = self.gate.check(&parts.method, parts.uri.path()) {
            let caller = who::name(
                Some(&self.peer),
                parts.headers.get(CALLER_HEADER).and_then(|v| v.to_str().ok()),
                parts.headers.get(USER_AGENT).and_then(|v| v.to_str().ok()),
                process_name,
            );
            self.book.record(Entry {
                ts: now(),
                caller,
                method: parts.method.to_string(),
                path: parts.uri.path().to_string(),
                op: None,
                status: status.as_u16(),
                from: spend::BY_HUB,
                rate: Rate::default(),
                ms: 0,
                refused: Some("gate".to_string()),
                cache: None,
                token: None,
            });
            return Box::pin(async move { Ok(refuse(status, why)) });
        }
        parts.extensions.insert(self.peer.clone());
        let body = body.map_err(|e| Box::new(e) as BoxError).boxed_unsync();
        Box::pin(self.inner.call(Request::from_parts(parts, body)))
    }
}

/// Serve one connection over HTTP/1.1. A caller that hangs up mid-answer is not an error of the
/// hub's; one that takes longer than [`HEADER_READ_TIMEOUT`] to send a request's head is hung up
/// on.
async fn serve_connection<I>(io: I, conn: Conn)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let svc = TowerToHyperService::new(conn);
    let serving = {
        let mut http = hyper::server::conn::http1::Builder::new();
        // hyper keeps a header read timeout only when it has a timer to keep it with
        http.timer(TokioTimer::new()).header_read_timeout(HEADER_READ_TIMEOUT);
        http.serve_connection(TokioIo::new(io), svc)
    };
    let _ = serving.await;
}

/// Pause after a failed accept (out of file descriptors, say) instead of spinning.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

async fn accept_unix(l: UnixListener, stack: Stack, book: Arc<Book>, gate: Arc<Gate>) {
    let me = my_uid();
    loop {
        let stream = match l.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                cake_core::redacted_eprintln!("cake hub: accept on the socket failed: {e}");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        // the socket file is this user's alone; the kernel's word on who connected must agree
        let cred = stream.peer_cred().map(|c| (c.uid(), c.pid()));
        let Some(peer) = let_in(&cred, me) else {
            let uid = cred.as_ref().ok().map(|c| c.0);
            cake_core::redacted_eprintln!("cake hub: refused a socket connection from uid {uid:?}, not this user's");
            continue;
        };
        let conn = Conn {
            peer,
            key: None,
            book: book.clone(),
            inner: stack.clone(),
            gate: gate.clone(),
        };
        tokio::spawn(serve_connection(stream, conn));
    }
}

async fn accept_tcp(l: TcpListener, key: Option<Arc<str>>, stack: Stack, book: Arc<Book>, gate: Arc<Gate>) {
    loop {
        let (stream, addr) = match l.accept().await {
            Ok(s) => s,
            Err(e) => {
                cake_core::redacted_eprintln!("cake hub: accept on TCP failed: {e}");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        let conn = Conn {
            peer: Peer::Tcp(addr),
            key: key.clone(),
            book: book.clone(),
            inner: stack.clone(),
            gate: gate.clone(),
        };
        tokio::spawn(serve_connection(stream, conn));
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
        assert_eq!(
            default_key(Path::new("/st/cake-hub/github.sock")),
            PathBuf::from("/st/cake-hub/hub.key")
        );
    }

    #[tokio::test]
    async fn a_socket_peer_is_let_in_only_as_this_user() {
        let me = my_uid();
        // a real socket's peer, read as accept_unix reads it: this process, so let in
        let (ours, _theirs) = tokio::net::UnixStream::pair().unwrap();
        let cred = ours.peer_cred().map(|c| (c.uid(), c.pid()));
        let pid = Some(std::process::id() as i32);
        assert_eq!(let_in(&cred, me), Some(Peer::Socket { pid }));
        // the refusals: a live one needs a peer of a second uid, which a test cannot make, so
        // these give let_in what the kernel would say then
        assert_eq!(let_in(&Ok((me.wrapping_add(1), pid)), me), None, "another uid");
        let unknown = Err(std::io::Error::other("the kernel could not say"));
        assert_eq!(let_in(&unknown, me), None, "the kernel could not say");
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().mode() & 0o777
    }

    #[test]
    fn a_private_dir_is_made_0700_and_an_open_one_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("a/b");
        private_dir(&d).unwrap();
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&tmp.path().join("a")), 0o700, "a parent it made too");
        private_dir(&d).unwrap();

        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o750)).unwrap();
        let e = private_dir(&d).unwrap_err().to_string();
        assert!(e.contains("open to group or others"), "{e}");
        assert_eq!(mode(&d), 0o750, "never loosened or tightened by the hub");

        let f = tmp.path().join("file");
        std::fs::write(&f, "").unwrap();
        assert!(private_dir(&f).is_err());
    }

    #[test]
    fn a_private_dir_under_a_parent_others_may_write_is_refused_unless_it_is_sticky() {
        let tmp = tempfile::tempdir().unwrap();
        let open = tmp.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let d = open.join("a/hub");
        let e = private_dir(&d).unwrap_err().to_string();
        assert!(e.contains("not a sticky directory") && e.contains(&open.display().to_string()), "{e}");
        assert_eq!(mode(&open), 0o777, "never changed by the hub");

        // sticky, as /tmp is (and this user's): no other user can rename what is in it
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o1777)).unwrap();
        private_dir(&d).unwrap();
    }

    #[test]
    fn a_key_is_64_hex_digits_written_0600_and_new_at_each_start() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("hub.key");
        let (a, b) = (new_key().unwrap(), new_key().unwrap());
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()), "{a}");
        assert_ne!(a, b);
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_key(&p, &a).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), a);
        assert_eq!(mode(&p), 0o600, "a new file, not the old one's mode");
        assert!(!tmp.path().join("hub.key.new").exists(), "renamed into place");

        // a link planted at the key file, or at the file it is written to first, is replaced,
        // never followed
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::write(&elsewhere, "theirs").unwrap();
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &p).unwrap();
        std::os::unix::fs::symlink(&elsewhere, tmp.path().join("hub.key.new")).unwrap();
        write_key(&p, &b).unwrap();
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "theirs");
        assert!(!std::fs::symlink_metadata(&p).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), b);
    }

    #[test]
    fn one_hub_holds_a_key_file_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("hub.key");
        let first = claim_key(&p).unwrap();
        assert_eq!(mode(&tmp.path().join("hub.key.lock")), 0o600);
        let e = claim_key(&p).unwrap_err().to_string();
        assert!(e.contains("key file of another hub"), "{e}");
        drop(first);
        claim_key(&p).unwrap();
    }
}
