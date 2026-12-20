//! Budget: keeps the last of each of GitHub's hourly pools for key runs, and stops a caller that
//! is looping.
//!
//! - **What is left.** The last reading of each pool (`core`, `graphql`, `search`, …), from the
//!   `x-ratelimit-resource`, `-limit`, `-remaining` and `-reset` headers of every answer that
//!   passes. The hub reads nothing of its own; a `GET /rate_limit` that passes (it costs nothing)
//!   updates every pool its body names. That request goes on without the caller's
//!   `Accept-Encoding`, so its answer comes back uncompressed and readable (gh asks for gzip).
//!   A reading from a window already over is dropped, and in one window the lowest `remaining`
//!   stands, so a slow answer cannot raise it. Each reset window is kept on its own, since
//!   GitHub's answers for one token can name more than one counter under one pool, each with
//!   its own reset (measured 2026-12-13: `GET /rate_limit` said thousands of `graphql` points
//!   left while GraphQL queries were refused at 0 under another reset). A request is held by
//!   the emptiest window of its pool, as it cannot say beforehand which counter it will spend.
//! - **What `rate_limit` says.** A `GET /rate_limit` answer that passes is lowered, pool by pool,
//!   to the emptiest window the hub knows when that has less left (`used` follows), and marked
//!   [`LOWERED`]: `cake budget`, `gh api rate_limit` and a dashboard that read it through the hub
//!   see the counter that is running out, not only the one GitHub's answer reads. Nothing is
//!   ever raised.
//! - **The reserve.** The rule is [`crate::reserve`]'s, the same one `cake budget` applies. A
//!   background request whose pool has been seen, whose window is not over and which has the
//!   reserve or less left gets a 429 and is never sent, unless it may write: a write goes on
//!   marked [`super::pace::Reserved`], and Pace holds it until the pool resets. A pool not yet seen (or whose window is
//!   over) is no reason to refuse: the request goes, and its answer says. A key run (Who's
//!   [`Caller::kind`]) is never refused here; GitHub refuses it when the pool is empty. A read
//!   (a `GET`, or a GraphQL query) it would refuse is first marked and passed to the Cache, which
//!   answers it with its last good copy, stale, or says it has none; only then is it refused
//!   (cache.rs, "Serve-stale").
//! - **Loops.** A background caller (its name, user agent and, on the socket, its process's
//!   session) sending the same method, path with its query, and body more than `loop_limit`
//!   times in [`LOOP_WINDOW`] gets a 429 that says it is looping and names the request. A body is
//!   read when it has a Content-Length of at most 64 KiB; a request whose body is not read
//!   (chunked, or larger) cannot be told from another to the same path, so it is never counted.
//!   Refusals do not count, so a looping caller gets `loop_limit` sends a minute through. Key
//!   runs are exempt.
//! - **The event.** The first reading in a reset window that puts a pool at or under its reserve
//!   is said once on stderr and, with `--on-reserve`, runs that command with `--` and then the
//!   pool's name, remaining and reset (Unix seconds) as its last arguments, on a thread of its
//!   own: no request waits for it, and it is stopped after [`HOOK_TIMEOUT`]. It runs without any
//!   environment variable whose name holds `TOKEN` (`GH_TOKEN`, `GITHUB_TOKEN`, …), so the hub's
//!   token stays in the hub. A pool whose windows are shorter than an hour (`search`,
//!   `code_search`: a minute) is said at most once per [`ANNOUNCE_GAP`].
//!
//! Each refusal is written into the spend [`Book`] with `refused: "reserve"` or `"loop"`.
//!
//! A hub that holds one token keeps one set of pools and loop counts for every caller. A
//! passthrough stack ([`BudgetLayer::per_caller`]), where each request goes under its own
//! `Authorization`, keeps them per token, by the cache's keyed hash of it ([`TokenId`]): one
//! token at its reserve, or looping, never refuses another token's request.

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue, RETRY_AFTER, TRANSFER_ENCODING};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Body as _;
use serde_json::{Value, json};
use tower_layer::Layer;
use tower_service::Service;

use super::cache::{AtReserve, CacheStore, NoStale, TokenId, is_query};
use super::pace::{Reserved, may_write};
use super::pool::PoolAuth;
use super::spend::{BY_HUB, Book, Entry, Rate, SPEND_PATH, graphql_operation, rate};
use super::who::Caller;
use super::{Body, BoxFuture, ByHub, full, now, plain, refuse};
use crate::reserve::{Caller as Kind, Pool, Verdict, reserve_of, verdict};

/// GitHub's own reading of every pool; free, and read only when a caller asks.
pub const RATE_LIMIT_PATH: &str = "/rate_limit";

/// Set on a `GET /rate_limit` answer the hub lowered to a counter it knows is emptier.
pub const LOWERED: &str = "x-cake-rate-limit";

/// How many times a minute a background caller may send one request, unless told otherwise.
pub const LOOP_LIMIT: usize = 20;

/// The window the loop limit counts over.
pub const LOOP_WINDOW: Duration = Duration::from_secs(60);

/// Two resets closer than this, in seconds, are the same window (windows are an hour apart).
const SAME_WINDOW: u64 = 60;

/// Past this many requests being counted for loops, the ones idle for a window are forgotten.
const LOOP_KEYS: usize = 10_000;

/// Past this many pools kept (a few per token), the ones whose window is over are forgotten.
const POOL_KEYS: usize = 10_000;

/// The most reset windows kept for one token's pool (GitHub keeps two for `graphql`).
const WINDOWS: usize = 4;

/// The loop counts are swept at most this often, so a busy minute does not scan them all on
/// every request.
const PRUNE_EVERY: Duration = Duration::from_secs(1);

/// The largest request body read to tell one request from another.
const BODY_MAX: u64 = 64 * 1024;

/// A pool whose windows are shorter than this, in seconds, is a per-minute pool.
const HOUR: u64 = 3600;

/// The least time, in seconds, between two announcements of one per-minute pool's reserve.
pub const ANNOUNCE_GAP: u64 = 15 * 60;

/// How long the `--on-reserve` command may run before it is stopped.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// The pool a request spends from, as GitHub names it in `x-ratelimit-resource`: `graphql` for
/// `POST …/graphql`, `code_search` and `search` under `/search/`, `core` for the rest. None for a
/// request that spends nothing (`GET /rate_limit`, the hub's own `/_cake/spend`).
pub fn resource_of(method: &Method, path: &str) -> Option<&'static str> {
    if path == RATE_LIMIT_PATH || path == SPEND_PATH {
        None
    } else if *method == Method::POST && path.ends_with("/graphql") {
        Some("graphql")
    } else if path.starts_with("/search/code") {
        Some("code_search")
    } else if path.starts_with("/search/") {
        Some("search")
    } else {
        Some("core")
    }
}

/// The pool an answer's rate-limit headers describe, when they name all four of resource,
/// limit, remaining and reset.
pub fn pool_of(r: &Rate) -> Option<Pool> {
    Some(Pool {
        name: r.resource.clone()?,
        limit: r.limit?,
        remaining: r.remaining?,
        reset: r.reset?,
    })
}

/// Every pool a `GET /rate_limit` answer names under `resources`, by GitHub's names (`core`,
/// `graphql`, `search`, …); one without limit, remaining and reset is left out.
pub fn rate_limit_pools(v: &Value) -> Vec<Pool> {
    let Some(resources) = v["resources"].as_object() else {
        return vec![];
    };
    resources
        .iter()
        .filter_map(|(name, p)| {
            Some(Pool {
                name: name.clone(),
                limit: p["limit"].as_u64()?,
                remaining: p["remaining"].as_u64()?,
                reset: p["reset"].as_u64()?,
            })
        })
        .collect()
}

/// Lower each pool a `GET /rate_limit` answer names under `resources` (and its `rate`, the
/// `core` pool) to `emptiest(name)` when that has less left: GitHub's answer reads one of a
/// token's `graphql` counters, and the hub may know another that is emptier. `used` follows
/// `remaining`. Returns whether anything was lowered.
pub fn lower_rate_limit(v: &mut Value, emptiest: impl Fn(&str) -> Option<Pool>) -> bool {
    let mut lowered = false;
    let mut lower = |name: &str, p: &mut Value| {
        let Some(e) = emptiest(name) else { return };
        if p["remaining"].as_u64().is_some_and(|r| e.remaining < r) {
            p["remaining"] = json!(e.remaining);
            p["limit"] = json!(e.limit);
            p["used"] = json!(e.limit.saturating_sub(e.remaining));
            p["reset"] = json!(e.reset);
            lowered = true;
        }
    };
    if let Some(resources) = v["resources"].as_object_mut() {
        for (name, p) in resources.iter_mut() {
            lower(name, p);
        }
    }
    if v["rate"].is_object() {
        lower("core", &mut v["rate"]);
    }
    lowered
}

/// `HH:MMZ` of a Unix time.
fn clock(unix: u64) -> String {
    format!("{:02}:{:02}Z", unix % 86_400 / 3600, unix % 3600 / 60)
}

/// What a background caller is told at the reserve.
pub fn reserve_message(p: &Pool) -> String {
    format!(
        "GitHub budget reserve reached: {} of {} {} left until {}; key runs only.",
        p.remaining,
        p.limit,
        p.name,
        clock(p.reset)
    )
}

/// The request a loop is counted by: who (name, user agent, and the session it runs in when the
/// socket names its process), the method, the path with its query, and the body. Only a request
/// whose body was read (or that has none) is counted at all.
pub fn loop_key(caller: &Caller, session: Option<i32>, method: &Method, target: &str, body: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    (&caller.label, &caller.agent, session, method.as_str(), target, body).hash(&mut h);
    h.finish()
}

/// The session of socket caller `pid`, so one session's loop is not another's: its session id
/// (`getsid`), else its own pid. A shell loop that starts a new gh each time stays in one session.
pub fn session_of(pid: i32) -> i32 {
    // SAFETY: getsid reads one process's session id; it takes no pointers
    let sid = unsafe { libc::getsid(pid) };
    if sid > 0 { sid } else { pid }
}

/// A request with what tells its body apart: a body of known length (its Content-Length, or none
/// at all) of at most [`BODY_MAX`] is read whole and handed on as the same bytes; any other
/// (chunked, or larger) streams through unread, with none.
pub(super) async fn peek_body(req: Request<Body>) -> Result<(Request<Body>, Option<Bytes>), Response<Body>> {
    let chunked = req.headers().contains_key(TRANSFER_ENCODING);
    let size = req.body().size_hint().exact();
    match size {
        _ if chunked => return Ok((req, None)),
        Some(0) => return Ok((req, Some(Bytes::new()))),
        Some(n) if n <= BODY_MAX => {}
        _ => return Ok((req, None)),
    }
    let (parts, body) = req.into_parts();
    let bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => {
            let why = format!("cake hub: the request body could not be read: {e}\n");
            return Err(refuse(StatusCode::BAD_REQUEST, why));
        }
    };
    Ok((Request::from_parts(parts, full(bytes.clone())), Some(bytes)))
}

/// Is `name` an environment variable that may hold a token (its name holds `TOKEN`, in any
/// case)? None of them reach the `--on-reserve` command.
pub fn is_token_var(name: &OsStr) -> bool {
    name.to_string_lossy().to_ascii_uppercase().contains("TOKEN")
}

fn same_window(a: u64, b: u64) -> bool {
    a.abs_diff(b) < SAME_WINDOW
}

/// Whose pools: the token a request was made under in a passthrough stack, or none for a hub
/// that sends every request under its one token.
type Whose = Option<TokenId>;

#[derive(Debug, Default)]
struct State {
    /// the last reading of each pool, by whose it is and GitHub's name: one per reset window not
    /// yet over, since GitHub's answers for one token can name more than one counter under one
    /// pool, each with its own reset
    pools: HashMap<(Whose, String), Vec<Pool>>,
    /// the reset of each window a pool's reserve was announced in, and when (Unix seconds)
    announced: HashMap<(Whose, String), Vec<(u64, u64)>>,
    /// when each request (by whose and [`loop_key`]) was sent, within the last window
    recent: HashMap<(Whose, u64), VecDeque<Instant>>,
    /// when `recent` was last swept
    pruned: Option<Instant>,
}

/// What the Budget layer knows, shared by every connection: the pools as last seen, and the
/// requests sent in the last minute, each kept apart by the token they were made under (a
/// token-holding hub has one: `None`).
#[derive(Debug)]
pub struct Limits {
    state: Mutex<State>,
    loop_limit: usize,
    on_reserve: Option<Vec<String>>,
}

impl Limits {
    /// Refuse a background caller's request past `loop_limit` sends a minute (0: never), and run
    /// `on_reserve` (a program and its first arguments) when a pool first reaches its reserve in
    /// a window.
    pub fn new(loop_limit: usize, on_reserve: Option<Vec<String>>) -> Self {
        Limits {
            state: Mutex::default(),
            loop_limit,
            on_reserve: on_reserve.filter(|c| !c.is_empty()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take in one reading of `whose` pool at `now` (Unix seconds). Returns the pool when this is
    /// the first reading in its window that puts it at or under the reserve (the one to
    /// announce), unless it is a per-minute pool that was announced less than [`ANNOUNCE_GAP`]
    /// ago.
    ///
    /// Each reset window is kept on its own: GitHub's answers for one token can name more than one
    /// `graphql` counter, each with its own reset, so a reading of one window never stands in for
    /// another. A reading whose window is already over is dropped.
    pub fn see(&self, whose: Whose, p: Pool, now: u64) -> Option<Pool> {
        if p.limit == 0 || p.reset <= now {
            return None;
        }
        let mut st = self.lock();
        if st.pools.len() > POOL_KEYS {
            // many tokens: forget the pools whose windows are over, as an unseen pool is no refusal
            st.pools.retain(|_, ws| {
                ws.retain(|w| w.reset > now);
                !ws.is_empty()
            });
        }
        let name = (whose, p.name.clone());
        let windows = st.pools.entry(name.clone()).or_default();
        windows.retain(|w| w.reset > now);
        let kept = match windows.iter_mut().find(|w| same_window(w.reset, p.reset)) {
            Some(old) => {
                if p.remaining >= old.remaining {
                    return None;
                }
                *old = Pool {
                    reset: old.reset.max(p.reset),
                    ..p
                };
                old.clone()
            }
            None => {
                windows.push(p.clone());
                if windows.len() > WINDOWS {
                    // too many windows: the one with the most left goes, as it holds nothing back (an idle
                    // counter's reset slides with the clock, and must never push out an empty one)
                    let fullest = (0..windows.len()).max_by_key(|&i| windows[i].remaining)?;
                    windows.swap_remove(fullest);
                }
                p
            }
        };
        if verdict(&kept, Kind::Background) == Verdict::Go {
            return None;
        }
        if st.announced.len() > POOL_KEYS {
            st.announced.retain(|_, ws| {
                ws.retain(|&(reset, at)| reset > now || now.saturating_sub(at) < ANNOUNCE_GAP);
                !ws.is_empty()
            });
        }
        let said = st.announced.entry(name).or_default();
        said.retain(|&(reset, at)| reset > now || now.saturating_sub(at) < ANNOUNCE_GAP);
        for &(reset, at) in said.iter() {
            if same_window(reset, kept.reset) {
                return None;
            }
            // a window over less than an hour before this one: a per-minute pool, said at most
            // once per gap (a second counter's window that is not over is no reason to stay quiet)
            if reset <= now && kept.reset.abs_diff(reset) < HOUR && now.saturating_sub(at) < ANNOUNCE_GAP {
                return None;
            }
        }
        if said.len() >= WINDOWS * 2 {
            said.remove(0);
        }
        said.push((kept.reset, now));
        Some(kept)
    }

    /// `whose` pool `resource` as last seen, when it is kept for key runs at `now`: of its
    /// windows not over, the one with the least left, when that is the reserve or less. A
    /// request cannot say beforehand which of a pool's counters it will spend, so the emptiest
    /// one decides.
    pub fn held(&self, whose: Whose, resource: &str, now: u64) -> Option<Pool> {
        self.emptiest(whose, resource, now)
            .filter(|p| verdict(p, Kind::Background) != Verdict::Go)
    }

    /// Of `whose` pool `resource`'s windows not over at `now`, the one with the least left.
    pub fn emptiest(&self, whose: Whose, resource: &str, now: u64) -> Option<Pool> {
        let st = self.lock();
        st.pools
            .get(&(whose, resource.to_string()))?
            .iter()
            .filter(|w| w.reset > now)
            .min_by_key(|w| w.remaining)
            .cloned()
    }

    /// Count one send of `whose` request `key` at `at`. None while it was sent fewer than
    /// `loop_limit` times in the last [`LOOP_WINDOW`] (and this send is counted); else how long
    /// until the oldest of those leaves the window (and this send is not counted).
    pub fn looping(&self, whose: Whose, key: u64, at: Instant) -> Option<Duration> {
        if self.loop_limit == 0 {
            return None;
        }
        let mut st = self.lock();
        if st.recent.len() > LOOP_KEYS && st.pruned.is_none_or(|t| at.duration_since(t) >= PRUNE_EVERY) {
            st.pruned = Some(at);
            st.recent
                .retain(|_, q| q.back().is_some_and(|t| at.duration_since(*t) < LOOP_WINDOW));
        }
        let q = st.recent.entry((whose, key)).or_default();
        while q.front().is_some_and(|t| at.duration_since(*t) >= LOOP_WINDOW) {
            q.pop_front();
        }
        if q.len() >= self.loop_limit {
            let oldest = *q.front()?;
            return Some(LOOP_WINDOW.saturating_sub(at.duration_since(oldest)));
        }
        q.push_back(at);
        None
    }

    /// Say that `p` reached its reserve: one line on stderr, and the `--on-reserve` command on a
    /// thread of its own, never waited for by a request: `--`, then the pool's name, remaining
    /// and reset, with no token variable in its environment, stopped after [`HOOK_TIMEOUT`].
    pub fn announce(&self, p: &Pool) {
        cake_core::redacted_eprintln!("cake hub: {}", reserve_message(p));
        let Some(cmd) = self.on_reserve.clone() else {
            return;
        };
        let args = [p.name.clone(), p.remaining.to_string(), p.reset.to_string()];
        std::thread::spawn(move || {
            let Some((program, lead)) = cmd.split_first() else {
                return;
            };
            // Caller-named by design (`--on-reserve CMD`). Passed back in: PATH, HOME, TMPDIR,
            // LANG, LC_ALL. No token variable and nothing else of the hub's environment.
            let mut c = match cake_core::pinned_tools::caller_program(
                program,
                &["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"],
            ) {
                Ok(c) => c,
                Err(e) => {
                    cake_core::redacted_eprintln!("cake hub: --on-reserve {program} could not run: {e}");
                    return;
                }
            };
            // `--` first: a pool name can never be read as an option. stdout and stderr go to
            // /dev/null: the program's own output never reaches the hub's terminal unredacted, and
            // the hub reports only its exit, through seal::emit
            c.args(lead)
                .arg("--")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            for (name, _) in std::env::vars_os() {
                if is_token_var(&name) {
                    c.env_remove(name);
                }
            }
            let mut child = match c.spawn() {
                Ok(child) => child,
                Err(e) => {
                    cake_core::redacted_eprintln!("cake hub: --on-reserve {program} could not run: {e}");
                    return;
                }
            };
            let deadline = Instant::now() + HOOK_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(s)) if s.success() => return,
                    Ok(Some(s)) => {
                        cake_core::redacted_eprintln!("cake hub: --on-reserve {program}: {s}");
                        return;
                    }
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                    Ok(None) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        cake_core::redacted_eprintln!(
                            "cake hub: --on-reserve {program} ran longer than {} seconds and was stopped",
                            HOOK_TIMEOUT.as_secs()
                        );
                        return;
                    }
                    Err(e) => {
                        cake_core::redacted_eprintln!("cake hub: --on-reserve {program} could not be waited for: {e}");
                        return;
                    }
                }
            }
        });
    }
}

/// JSON, unless the caller asked for plain text and not JSON.
fn wants_json(h: &HeaderMap) -> bool {
    let accept = h.get(ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or("");
    accept.contains("json") || !accept.contains("text/plain")
}

/// A 429 the hub writes itself: `message` as GitHub's error shape (`message`, beside `details`)
/// or as plain text, and `Retry-After` in seconds (at least 1).
fn refusal(as_json: bool, message: &str, mut details: Value, retry_after: u64) -> Response<Body> {
    let mut r = if as_json {
        details["message"] = Value::String(message.to_string());
        let mut r = Response::new(full(format!("{details}\n")));
        r.headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
        r
    } else {
        plain(StatusCode::TOO_MANY_REQUESTS, format!("{message}\n"))
    };
    *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    r.headers_mut().insert(RETRY_AFTER, HeaderValue::from(retry_after.max(1)));
    r.extensions_mut().insert(ByHub);
    r
}

/// The spend line of an answer the Budget made itself and Spend never saw: `status`, from the
/// hub, and `refused` when it is a refusal of the Budget's.
#[allow(clippy::too_many_arguments)]
fn hub_line(
    caller: Caller,
    token: Whose,
    method: &Method,
    path: String,
    op: Option<String>,
    rate: Rate,
    status: StatusCode,
    refused: Option<&str>,
) -> Entry {
    Entry {
        ts: now(),
        caller,
        method: method.to_string(),
        path,
        op,
        status: status.as_u16(),
        from: BY_HUB,
        rate,
        ms: 0,
        refused: refused.map(str::to_string),
        cache: None,
        token,
    }
}

/// Whether a request only reads, so the Cache may answer it stale at the reserve: a `GET`, or a
/// `POST …/graphql` whose body, read whole, is one query. A write never is.
fn reads(method: &Method, path: &str, body: Option<&[u8]>) -> bool {
    if *method == Method::GET {
        return true;
    }
    *method == Method::POST
        && path.ends_with("/graphql")
        && body
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
            .is_some_and(|v| v.get("query").and_then(Value::as_str).is_some_and(is_query))
}

/// The spend line of a refused request.
fn refused(caller: Caller, token: Whose, method: &Method, path: String, op: Option<String>, rate: Rate, why: &str) -> Entry {
    hub_line(caller, token, method, path, op, rate, StatusCode::TOO_MANY_REQUESTS, Some(why))
}

/// The Budget layer: see the module. Sits between Who (it reads Who's [`Caller`]) and Spend.
#[derive(Debug, Clone)]
pub struct BudgetLayer {
    limits: Arc<Limits>,
    book: Arc<Book>,
    /// in a passthrough stack, what knows each request's token ([`TokenId`]); none in a hub that
    /// holds one token
    tokens: Option<Arc<CacheStore>>,
}

impl BudgetLayer {
    /// For a hub that sends every request under its one token: one set of pools for all.
    pub fn new(limits: Arc<Limits>, book: Arc<Book>) -> Self {
        BudgetLayer {
            limits,
            book,
            tokens: None,
        }
    }

    /// For a passthrough stack, where each request goes under its own `Authorization`: each
    /// token's pools and loop counts are kept apart, under the [`TokenId`] `store` knows it by,
    /// and each request (`/_cake/spend` too) carries its [`TokenId`] on to the layers below.
    pub fn per_caller(limits: Arc<Limits>, book: Arc<Book>, store: Arc<CacheStore>) -> Self {
        BudgetLayer {
            limits,
            book,
            tokens: Some(store),
        }
    }
}

impl<S> Layer<S> for BudgetLayer {
    type Service = Budget<S>;

    fn layer(&self, inner: S) -> Budget<S> {
        Budget {
            inner,
            limits: self.limits.clone(),
            book: self.book.clone(),
            tokens: self.tokens.clone(),
        }
    }
}

/// See [`BudgetLayer`].
#[derive(Debug, Clone)]
pub struct Budget<S> {
    inner: S,
    limits: Arc<Limits>,
    book: Arc<Book>,
    tokens: Option<Arc<CacheStore>>,
}

/// The inner service's call, boxed: what the Budget's future holds in place of `S::Future`.
type Sender = Box<dyn FnOnce(Request<Body>) -> BoxFuture<Result<Response<Body>, Infallible>> + Send>;

impl<S> Service<Request<Body>> for Budget<S>
where
    S: Service<Request<Body>, Response = Response<Body>, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<Response<Body>, Infallible>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<Body>) -> Self::Future {
        // the service polled ready is the one that is called; a clone stays for the next call
        let ready = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, ready);
        // whose pools: set before `/_cake/spend` passes, so Spend shows the asker its own calls. A
        // read the Pool layer sends under an App pool comes with the pool's own identity.
        let pooled = req.extensions().get::<PoolAuth>().is_some();
        let whose: Whose = req
            .extensions()
            .get::<TokenId>()
            .copied()
            .or_else(|| self.tokens.as_ref().map(|store| store.token_id(req.headers())));
        if let Some(token) = whose {
            req.extensions_mut().insert(token);
        }
        if req.uri().path() == SPEND_PATH {
            return Box::pin(inner.call(req));
        }
        // the inner call is boxed out here, so the async block below holds neither `S` nor
        // `S::Future` (a generic future awaited in a boxed `async move` trips rustc's "`Send` is
        // not general enough", rust-lang/rust#102211)
        let send: Sender = Box::new(move |req: Request<Body>| -> BoxFuture<Result<Response<Body>, Infallible>> {
            Box::pin(inner.call(req))
        });
        let limits = self.limits.clone();
        let book = self.book.clone();
        Box::pin(async move {
            let caller = req.extensions().get::<Caller>().cloned().unwrap_or_else(|| Caller {
                label: "unknown".into(),
                ..Caller::default()
            });
            let method = req.method().clone();
            let path = req.uri().path().to_string();
            let target = req
                .uri()
                .path_and_query()
                .map_or_else(|| path.clone(), |p| p.as_str().to_string());
            let as_json = wants_json(req.headers());
            let mut req = req;
            if method == Method::GET && path == RATE_LIMIT_PATH {
                // gh asks for gzip, and the hub decodes nothing: without this the body below
                // could not be read, and only the headers' one pool would be learned
                req.headers_mut().remove(ACCEPT_ENCODING);
            }
            let (req, body): (Request<Body>, Option<Bytes>) = match peek_body(req).await {
                Ok(peeked) => peeked,
                Err(bad) => {
                    // the hub's 400, logged like any other answer: Spend never sees this request
                    book.record(hub_line(caller, whose, &method, path, None, Rate::default(), bad.status(), None));
                    return Ok(bad);
                }
            };
            let op = match resource_of(&method, &path) {
                Some("graphql") => body.as_deref().and_then(graphql_operation),
                _ => None,
            };
            // TRUST POINT: `caller.kind` is believed here. On the socket it comes from a lease;
            // on TCP from `X-Cake-Caller-Kind: key-run` (who.rs, `kind`). That header is covered
            // by the hub's TCP key: `admit` runs in `Conn` (mod.rs) before the stack, and a TCP
            // request without the key from the 0600 key file never reaches Who or this layer. So
            // a TCP key run is a caller that could read this user's key file, not any client
            // that reaches the loopback port; it is still not a lock against this user's own
            // processes.
            let mut req = req;
            if caller.kind == Kind::Background {
                let held = resource_of(&method, &path).and_then(|r| limits.held(whose, r, now()));
                // a write at the reserve is not refused: Pace holds it until the pool resets
                let held = match held {
                    Some(p) if may_write(&method, &path, body.as_deref()) => {
                        req.extensions_mut().insert(Reserved { reset: p.reset });
                        None
                    }
                    held => held,
                };
                if let Some(p) = held {
                    let message = reserve_message(&p);
                    let details = json!({
                        "refused": "reserve",
                        "resource": p.name,
                        "limit": p.limit,
                        "remaining": p.remaining,
                        "reserve": reserve_of(&p),
                        "reset": p.reset,
                    });
                    let seen = Rate {
                        resource: Some(p.name.clone()),
                        limit: Some(p.limit),
                        remaining: Some(p.remaining),
                        used: None,
                        reset: Some(p.reset),
                    };
                    if reads(&method, &path, body.as_deref()) {
                        // the Cache answers a read with its last good copy, stale, or says it has
                        // none (`NoStale`); it never sends it on (cache.rs, "Serve-stale")
                        req.extensions_mut().insert(AtReserve);
                        let res: Response<Body> = match send(req).await {
                            Ok(r) => r,
                            Err(never) => match never {},
                        };
                        if res.extensions().get::<NoStale>().is_none() {
                            return Ok(res);
                        }
                    }
                    book.record(refused(caller, whose, &method, path, op, seen, "reserve"));
                    return Ok(refusal(as_json, &message, details, p.reset.saturating_sub(now())));
                }
                // a body not read cannot be told from another to the same path: never refuse
                // what could not be told apart, so such a request is not counted at all
                let looping = body.as_deref().and_then(|bytes| {
                    let session = caller.pid.map(session_of);
                    limits.looping(whose, loop_key(&caller, session, &method, &target, bytes), Instant::now())
                });
                if let Some(wait) = looping {
                    let named = match &op {
                        Some(op) => format!("{method} {path} ({op})"),
                        None => format!("{method} {path}"),
                    };
                    let message = format!(
                        "Looping: {named} was sent more than {} times in {} seconds by {}; refused until it slows down.",
                        limits.loop_limit,
                        LOOP_WINDOW.as_secs(),
                        caller.label
                    );
                    let details = json!({
                        "refused": "loop",
                        "request": named,
                        "limit": limits.loop_limit,
                        "window": LOOP_WINDOW.as_secs(),
                    });
                    book.record(refused(caller, whose, &method, path, op, Rate::default(), "loop"));
                    return Ok(refusal(as_json, &message, details, wait.as_secs_f64().ceil() as u64));
                }
            }
            let res: Response<Body> = match send(req).await {
                Ok(r) => r,
                Err(never) => match never {},
            };
            let mut crossed: Vec<Pool> = pool_of(&rate(res.headers()))
                .and_then(|p| limits.see(whose, p, now()))
                .into_iter()
                .collect();
            let res = if method == Method::GET && path == RATE_LIMIT_PATH && res.status().is_success() {
                let (mut parts, body) = res.into_parts();
                let bytes = match body.collect().await {
                    Ok(c) => c.to_bytes(),
                    Err(e) => {
                        let why = format!("cake hub: GitHub's rate limit answer could not be read: {e}\n");
                        return Ok(refuse(StatusCode::BAD_GATEWAY, why));
                    }
                };
                let mut bytes = bytes;
                if let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) {
                    crossed.extend(rate_limit_pools(&v).into_iter().filter_map(|p| limits.see(whose, p, now())));
                    // a reader of rate_limit (cake budget, gh api rate_limit, a dashboard) is told
                    // the emptiest counter the hub knows, not only the one GitHub's answer reads
                    let at = now();
                    if lower_rate_limit(&mut v, |name| limits.emptiest(whose, name, at)) {
                        parts.headers.remove(CONTENT_LENGTH);
                        parts.headers.insert(LOWERED, HeaderValue::from_static("emptiest-window"));
                        bytes = Bytes::from(v.to_string());
                    }
                }
                Response::from_parts(parts, full(bytes))
            } else {
                res
            };
            // an App pool at its reserve is not the user's budget: `--on-reserve` is for that alone
            if !pooled {
                for p in &crossed {
                    limits.announce(p);
                }
            }
            Ok::<Response<Body>, Infallible>(res)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(name: &str, remaining: u64, reset: u64) -> Pool {
        Pool {
            name: name.into(),
            limit: 5000,
            remaining,
            reset,
        }
    }

    #[test]
    fn a_request_spends_from_the_pool_github_names_for_it() {
        assert_eq!(resource_of(&Method::GET, "/repos/o/r/pulls/7"), Some("core"));
        assert_eq!(resource_of(&Method::POST, "/repos/o/r/issues/7/comments"), Some("core"));
        assert_eq!(resource_of(&Method::POST, "/graphql"), Some("graphql"));
        assert_eq!(resource_of(&Method::GET, "/search/issues"), Some("search"));
        assert_eq!(resource_of(&Method::GET, "/search/code"), Some("code_search"));
        assert_eq!(resource_of(&Method::GET, "/rate_limit"), None);
        assert_eq!(resource_of(&Method::GET, SPEND_PATH), None);
    }

    #[test]
    fn the_rate_limit_headers_make_a_pool_only_when_all_four_are_there() {
        let mut h = HeaderMap::new();
        h.insert("x-ratelimit-resource", "core".parse().unwrap());
        h.insert("x-ratelimit-limit", "5000".parse().unwrap());
        h.insert("x-ratelimit-remaining", "1499".parse().unwrap());
        h.insert("x-ratelimit-used", "3501".parse().unwrap());
        h.insert("x-ratelimit-reset", "1797002411".parse().unwrap());
        assert_eq!(pool_of(&rate(&h)), Some(pool("core", 1499, 1_797_002_411)));
        for gone in ["x-ratelimit-resource", "x-ratelimit-limit", "x-ratelimit-remaining", "x-ratelimit-reset"] {
            let mut h = h.clone();
            h.remove(gone);
            assert_eq!(pool_of(&rate(&h)), None, "without {gone}");
        }
    }

    #[test]
    fn the_rate_limit_answer_gives_every_pool_it_names() {
        let v = json!({
            "resources": {
                "core": {"limit": 5000, "used": 1481, "remaining": 3519, "reset": 1797002411u64},
                "graphql": {"limit": 5000, "used": 232, "remaining": 4768, "reset": 1797002448u64},
                "search": {"limit": 30, "used": 0, "remaining": 30, "reset": 1796998871u64},
                "odd": {"limit": 5000}
            },
            "rate": {"limit": 5000, "used": 1481, "remaining": 3519, "reset": 1797002411u64}
        });
        let mut ps = rate_limit_pools(&v);
        ps.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = ps.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["core", "graphql", "search"]);
        assert_eq!((ps[2].limit, ps[2].remaining), (30, 30));
        assert!(rate_limit_pools(&json!({"message": "Bad credentials"})).is_empty());
    }

    #[test]
    fn the_message_says_what_is_left_and_until_when() {
        // 1_797_002_411 is 15:20:11 UTC
        assert_eq!(
            reserve_message(&pool("core", 1500, 1_797_002_411)),
            "GitHub budget reserve reached: 1500 of 5000 core left until 15:20Z; key runs only."
        );
    }

    #[test]
    fn a_pool_is_held_at_the_reserve_until_its_window_ends() {
        let l = Limits::new(LOOP_LIMIT, None);
        let reset = 1_797_002_411;
        let now = reset - 1000;
        assert_eq!(l.held(None,"core", reset - 100), None, "not seen");
        assert_eq!(l.see(None,pool("core", 1501, reset), now), None);
        assert_eq!(l.held(None,"core", reset - 100), None, "over the reserve");
        assert_eq!(l.see(None,pool("core", 1500, reset), now), Some(pool("core", 1500, reset)), "announced");
        assert_eq!(l.held(None,"core", reset - 100), Some(pool("core", 1500, reset)));
        assert_eq!(l.held(None,"core", reset), None, "the window is over");
        assert_eq!(l.held(None,"graphql", reset - 100), None);
    }

    #[test]
    fn a_late_answer_does_not_raise_what_is_left_and_a_new_window_does() {
        let l = Limits::new(LOOP_LIMIT, None);
        let reset = 1_797_002_411;
        let now = reset - 1000;
        l.see(None,pool("core", 1400, reset), now);
        assert_eq!(l.see(None,pool("core", 1450, reset + 1), now), None, "same window, a slower answer");
        assert_eq!(l.held(None,"core", reset - 100).unwrap().remaining, 1400);
        assert_eq!(l.see(None,pool("core", 4999, reset - 3600), now), None, "a window already over");
        assert_eq!(l.held(None,"core", reset - 100).unwrap().remaining, 1400);
        assert_eq!(l.see(None,pool("core", 4999, reset + 3600), now), None, "a new window, well over the reserve");
        assert_eq!(l.held(None,"core", reset + 100), None);
    }

    #[test]
    fn the_reserve_is_announced_once_per_window() {
        let l = Limits::new(LOOP_LIMIT, None);
        let reset = 1_797_002_411;
        let now = reset - 1000;
        assert!(l.see(None,pool("core", 1500, reset), now).is_some());
        assert!(l.see(None,pool("core", 1499, reset), now).is_none());
        assert!(l.see(None,pool("core", 10, reset), now).is_none());
        assert!(l.see(None,pool("graphql", 3, reset), now).is_some(), "each pool its own");
        assert!(l.see(None,pool("core", 1200, reset + 3600), now + 1200).is_some(), "the next window");
        assert!(l.see(None,pool("core", 0, 0), now).is_none(), "an old window");
        let empty = Pool {
            limit: 0,
            ..pool("odd", 0, reset)
        };
        assert!(l.see(None,empty, now).is_none(), "a pool with no limit is no reading");
    }

    #[test]
    fn one_tokens_two_graphql_counters_are_kept_apart_and_the_emptier_one_holds() {
        // 23:37:56Z and 22:56:25Z: the counter queries were refused under, and the one rate_limit read
        let (repo, viewer) = (1_797_205_076, 1_797_202_585);
        let now = 1_797_201_774;
        let l = Limits::new(LOOP_LIMIT, None);
        assert_eq!(l.see(None, pool("graphql", 0, repo), now), Some(pool("graphql", 0, repo)));
        assert_eq!(l.see(None, pool("graphql", 3837, viewer), now), None, "the other counter, well off its reserve");
        assert_eq!(l.held(None, "graphql", now), Some(pool("graphql", 0, repo)), "a reading of one counter never stands in for the other");
        assert_eq!(l.see(None, pool("graphql", 1200, viewer), now + 60), Some(pool("graphql", 1200, viewer)), "each counter is announced");
        assert_eq!(l.held(None, "graphql", viewer + 1), Some(pool("graphql", 0, repo)), "the second counter's window is over");
        assert_eq!(l.held(None, "graphql", repo), None, "and then both are");
    }

    #[test]
    fn an_idle_counters_sliding_reset_never_pushes_out_an_empty_window() {
        let l = Limits::new(LOOP_LIMIT, None);
        let now = 1_797_201_774;
        l.see(None, pool("graphql", 0, now + 2000), now);
        // an idle counter says 5000 left, its reset an hour from whenever it is read
        for i in 0..8 {
            l.see(None, pool("graphql", 5000, now + 3600 + i * 120), now + i * 120);
        }
        assert_eq!(l.held(None, "graphql", now + 1000), Some(pool("graphql", 0, now + 2000)));
    }

    #[test]
    fn a_rate_limit_answer_is_lowered_to_the_emptier_counter_the_hub_knows() {
        let (repo, viewer) = (1_797_205_076u64, 1_797_202_585u64);
        let mut v = json!({
            "resources": {
                "core": {"limit": 5000, "used": 10, "remaining": 4990, "reset": viewer},
                "graphql": {"limit": 5000, "used": 1163, "remaining": 3837, "reset": viewer}
            },
            "rate": {"limit": 5000, "used": 10, "remaining": 4990, "reset": viewer}
        });
        let known = |name: &str| (name == "graphql").then(|| pool("graphql", 0, repo));
        assert!(lower_rate_limit(&mut v, known));
        assert_eq!(v["resources"]["graphql"], json!({"limit": 5000, "used": 5000, "remaining": 0, "reset": repo}));
        assert_eq!(v["resources"]["core"]["remaining"], 4990, "a pool the hub knows no emptier window of stays");
        assert_eq!(v["rate"]["remaining"], 4990);
        assert!(!lower_rate_limit(&mut v, known), "never raised, and lowered once");
    }

    #[test]
    fn a_per_minute_pool_is_announced_at_most_once_a_quarter_hour() {
        let l = Limits::new(LOOP_LIMIT, None);
        // search: 30 a minute, so its reserve is 15
        let search = |remaining, reset| Pool {
            name: "search".into(),
            limit: 30,
            remaining,
            reset,
        };
        let t = 1_797_000_000;
        assert!(l.see(None,search(15, t + 60), t).is_some());
        assert!(l.see(None,search(14, t + 60), t + 10).is_none(), "the same window");
        assert!(l.see(None,search(15, t + 120), t + 61).is_none(), "the next minute's window");
        assert!(l.see(None,search(15, t + 180), t + 121).is_none(), "and the one after");
        assert!(l.see(None,search(15, t + 60 + ANNOUNCE_GAP), t + ANNOUNCE_GAP).is_some(), "a quarter hour on");
    }

    #[test]
    fn a_request_sent_more_than_the_limit_in_a_minute_is_looping() {
        let l = Limits::new(3, None);
        let t = Instant::now();
        for i in 0..3 {
            assert_eq!(l.looping(None, 1,t + Duration::from_secs(i)), None);
        }
        let wait = l.looping(None, 1,t + Duration::from_secs(10)).unwrap();
        assert_eq!(wait, Duration::from_secs(50));
        assert_eq!(l.looping(None, 2,t + Duration::from_secs(10)), None, "another request");
        assert_eq!(l.looping(None, 1,t + Duration::from_secs(60)), None, "the first send left the window");
        assert!(Limits::new(0, None).looping(None, 1,t).is_none(), "0 turns it off");
    }

    #[test]
    fn a_loop_is_one_caller_one_request() {
        let gh = Caller {
            label: "gh".into(),
            agent: Some("GitHub CLI 2.98.0 Agent/claude-code_a_agent".into()),
            ..Caller::default()
        };
        let other = Caller {
            agent: Some("GitHub CLI 2.98.0 Agent/claude-code_b_agent".into()),
            ..gh.clone()
        };
        let none: &[u8] = &[];
        let get = Method::GET;
        let base = loop_key(&gh, Some(100), &get, "/repos/o/r/pulls/7", none);
        assert_eq!(base, loop_key(&gh, Some(100), &get, "/repos/o/r/pulls/7", none));
        assert_ne!(base, loop_key(&other, Some(100), &get, "/repos/o/r/pulls/7", none));
        assert_ne!(base, loop_key(&gh, Some(200), &get, "/repos/o/r/pulls/7", none), "another session");
        assert_ne!(base, loop_key(&gh, Some(100), &get, "/repos/o/r/pulls/7?page=2", none));
        assert_ne!(base, loop_key(&gh, Some(100), &Method::PATCH, "/repos/o/r/pulls/7", none));
        let q1 = loop_key(&gh, None, &Method::POST, "/graphql", br#"{"query":"{ a }"}"#.as_slice());
        let q2 = loop_key(&gh, None, &Method::POST, "/graphql", br#"{"query":"{ b }"}"#.as_slice());
        assert_ne!(q1, q2);
        let c1 = loop_key(&gh, None, &Method::POST, "/repos/o/r/issues/7/comments", br#"{"body":"one"}"#.as_slice());
        let c2 = loop_key(&gh, None, &Method::POST, "/repos/o/r/issues/7/comments", br#"{"body":"two"}"#.as_slice());
        assert_ne!(c1, c2, "a REST write's body counts too");
    }

    #[test]
    fn this_process_is_in_a_session() {
        let me = std::process::id() as i32;
        assert!(session_of(me) > 0);
    }

    #[test]
    fn no_token_variable_reaches_the_reserve_command() {
        for name in ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "npm_token"] {
            assert!(is_token_var(OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "HOME", "XDG_STATE_HOME", "GH_HOST"] {
            assert!(!is_token_var(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn a_refusal_is_json_unless_plain_text_was_asked_for() {
        let mut h = HeaderMap::new();
        assert!(wants_json(&h));
        h.insert(ACCEPT, "application/vnd.github+json".parse().unwrap());
        assert!(wants_json(&h));
        h.insert(ACCEPT, "text/plain".parse().unwrap());
        assert!(!wants_json(&h));
        let r = refusal(true, "m", json!({"refused": "loop"}), 0);
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()[RETRY_AFTER], "1");
        assert_eq!(r.headers()[CONTENT_TYPE], "application/json; charset=utf-8");
    }
}
