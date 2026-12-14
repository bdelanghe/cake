//! Spend: one JSON line per call, and `/_cake/spend`, the last hour's totals.
//!
//! Each line says who called (Who's [`Caller`]), what (method, path without its query, the
//! GraphQL operation's name when there is one), the status, and GitHub's rate-limit headers on
//! the answer (`x-ratelimit-resource`, `-limit`, `-remaining`, `-used`, `-reset`). The query
//! string is never logged: its values may hold anything. A request for [`SPEND_PATH`] is
//! answered here and never forwarded. The Budget layer, above this one, writes each call it
//! refuses into the same [`Book`], marked `refused`. A 304 to the Cache layer's own conditional
//! request is marked `cache: "revalidated"`, and the Cache writes each GraphQL query it answered
//! itself, marked `cache: "ttl"`.

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http::header::CONTENT_LENGTH;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tower_layer::Layer;
use tower_service::Service;

use super::cache::{REVALIDATED, Revalidating, STALE, TTL_HIT, TokenId};
use super::who::Caller;
use super::{Body, BoxFuture, ByHub, full, json_response, now, private_dir, refuse};

/// The path the hub answers itself, on either listener: the last hour's totals.
pub const SPEND_PATH: &str = "/_cake/spend";

/// What `/_cake/spend` sums over, in seconds.
const WINDOW: u64 = 3600;

/// The largest GraphQL request body read for its operation name. A larger one (or one without a
/// Content-Length) streams through unread and is logged without a name.
const PEEK_LIMIT: u64 = 64 * 1024;

/// At most this many calls are kept in memory for the totals.
const KEEP: usize = 100_000;

/// GitHub's rate-limit headers on one answer; each is absent when GitHub did not send it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Rate {
    /// `core`, `graphql`, `search`, …
    pub resource: Option<String>,
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    pub used: Option<u64>,
    /// when the pool is full again, Unix seconds
    pub reset: Option<u64>,
}

/// The `x-ratelimit-*` headers of an answer.
pub fn rate(h: &HeaderMap) -> Rate {
    let text = |n: &str| h.get(n).and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string());
    let num = |n: &str| text(n).and_then(|s| s.parse().ok());
    Rate {
        resource: text("x-ratelimit-resource").filter(|s| !s.is_empty()),
        limit: num("x-ratelimit-limit"),
        remaining: num("x-ratelimit-remaining"),
        used: num("x-ratelimit-used"),
        reset: num("x-ratelimit-reset"),
    }
}

/// One call, as logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// when the answer's head came back, Unix seconds
    pub ts: u64,
    #[serde(flatten)]
    pub caller: Caller,
    pub method: String,
    /// the path only, never the query
    pub path: String,
    /// the GraphQL operation's name
    pub op: Option<String>,
    pub status: u16,
    /// who answered: [`BY_UPSTREAM`] (GitHub, or the test's fake), or [`BY_HUB`] when the hub
    /// answered itself (a refusal, a 502, a 504)
    pub from: &'static str,
    #[serde(flatten)]
    pub rate: Rate,
    /// how long the answer's head took, milliseconds
    pub ms: u64,
    /// why the Budget layer refused the call, never sending it: `reserve` or `loop`; absent
    /// otherwise (the hub's other answers of its own, a guard's refusal among them, are told by
    /// `from` and `status`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    /// what the Cache layer did: `revalidated` (GitHub said 304 to its conditional request and
    /// the caller got the kept 200) or `ttl` (it answered a GraphQL query itself, never sending
    /// it); absent otherwise
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<String>,
    /// the token the call was made under, in a passthrough stack; never written to the log
    #[serde(skip)]
    pub token: Option<TokenId>,
}

/// [`Entry::from`] of an answer the upstream sent.
pub const BY_UPSTREAM: &str = "upstream";

/// [`Entry::from`] of an answer the hub made itself.
pub const BY_HUB: &str = "hub";

/// Who answered `r`: the hub when it marked the answer [`ByHub`], else the upstream.
fn answered_by(r: &Response<Body>) -> &'static str {
    if r.extensions().get::<ByHub>().is_some() { BY_HUB } else { BY_UPSTREAM }
}

/// The name of a named GraphQL operation (`query Name …`, `mutation Name …`), skipping leading
/// `#` comments; none for an anonymous one (`{ … }`, `query { … }`).
pub fn named_operation(query: &str) -> Option<String> {
    let mut rest = query;
    loop {
        rest = rest.trim_start();
        match rest.strip_prefix('#') {
            Some(comment) => rest = comment.split_once('\n').map_or("", |(_, after)| after),
            None => break,
        }
    }
    let kw = ["query", "mutation", "subscription"].into_iter().find(|k| rest.starts_with(*k))?;
    let after = &rest[kw.len()..];
    if !after.starts_with(char::is_whitespace) {
        return None;
    }
    let name: String = after
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The operation a GraphQL request body names: its `operationName`, else the name in its
/// `query`.
pub fn graphql_operation(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    if let Some(n) = v["operationName"].as_str().filter(|n| !n.is_empty()) {
        return Some(n.to_string());
    }
    named_operation(v["query"].as_str()?)
}

/// The totals of `entries` over the hour before `now`: calls per caller (and per resource
/// within each caller), and per resource the calls and the last rate-limit numbers seen.
/// Calls whose answer had no `x-ratelimit-resource` count under `none`. A call the Budget
/// refused was never sent, so it is not a call: it counts under its caller's `refused`, by reason, and
/// in the overall `refused`. A GraphQL query the cache answered was not sent either: it counts
/// under its caller's `cached` and in the overall `cached`. A kept answer the cache gave stale in
/// place of a refusal (`cache: "stale:<why>"`) is not a call either: it counts in the overall
/// `stale`, by why (`reserve`, `rate-limited`).
pub fn totals<'a>(entries: impl IntoIterator<Item = &'a Entry>, now: u64) -> Value {
    let since = now.saturating_sub(WINDOW);
    let mut calls = 0u64;
    let mut refused = 0u64;
    let mut cached = 0u64;
    let mut stale: BTreeMap<String, u64> = BTreeMap::new();
    let mut callers: BTreeMap<String, (u64, BTreeMap<String, u64>, BTreeMap<String, u64>, u64)> = BTreeMap::new();
    let mut resources: BTreeMap<String, (u64, Rate)> = BTreeMap::new();
    for e in entries.into_iter().filter(|e| e.ts >= since && e.ts <= now) {
        let c = callers.entry(e.caller.label.clone()).or_default();
        if let Some(why) = &e.refused {
            refused += 1;
            *c.2.entry(why.clone()).or_default() += 1;
            continue;
        }
        if e.cache.as_deref() == Some(TTL_HIT) {
            cached += 1;
            c.3 += 1;
            continue;
        }
        // a kept answer given in place of a refusal: the hub's, not a call
        if let Some(why) = e.cache.as_deref().and_then(|c| c.strip_prefix(STALE)?.strip_prefix(':')) {
            *stale.entry(why.to_string()).or_default() += 1;
            continue;
        }
        calls += 1;
        let resource = e.rate.resource.clone().unwrap_or_else(|| "none".into());
        c.0 += 1;
        *c.1.entry(resource.clone()).or_default() += 1;
        let r = resources.entry(resource).or_default();
        r.0 += 1;
        if e.rate.remaining.is_some() {
            r.1 = e.rate.clone();
        }
    }
    let callers: Map<String, Value> = callers
        .into_iter()
        .map(|(name, (n, by, no, hit))| (name, json!({"calls": n, "resources": by, "refused": no, "cached": hit})))
        .collect();
    let resources: Map<String, Value> = resources
        .into_iter()
        .map(|(name, (n, last))| {
            let v = json!({
                "calls": n,
                "limit": last.limit,
                "remaining": last.remaining,
                "used": last.used,
                "reset": last.reset,
            });
            (name, v)
        })
        .collect();
    json!({
        "since": since,
        "now": now,
        "calls": calls,
        "refused": refused,
        "cached": cached,
        "stale": stale,
        "callers": callers,
        "resources": resources,
    })
}

/// A call refused to a TCP caller that was not let in is logged at most once in this many
/// seconds.
pub const REFUSED_EVERY: u64 = 60;

/// The `refused` reason of a line about callers that were not let in (beside the Budget layer's
/// `reserve` and `loop`).
pub const NOT_LET_IN: &str = "not let in";

/// The refusals of callers that were not let in, since the last line about them.
#[derive(Debug, Default)]
struct Refused {
    /// when the last line was written, Unix seconds
    last: Option<u64>,
    /// refusals since then
    count: u64,
}

/// Where calls are written: the JSONL log (when there is one) and the last hour in memory.
#[derive(Debug, Default)]
pub struct Book {
    log: Option<Mutex<File>>,
    recent: Mutex<VecDeque<Entry>>,
    refused: Mutex<Refused>,
    /// the GitHub App read pools by owner, and the [`TokenId`] each one's calls are made under
    pools: Mutex<BTreeMap<String, TokenId>>,
}

impl Book {
    /// A book that appends to `log`, or keeps calls in memory only. The log is this user's
    /// alone: its directory is made 0700 if missing and refused if others may enter it, and the
    /// file is made 0600, or tightened to 0600 if it was there.
    pub fn open(log: Option<&Path>) -> std::io::Result<Book> {
        let log = match log {
            Some(p) => {
                // absolute first: a bare file name's directory is the current one, and is checked
                let p = std::path::absolute(p)?;
                if let Some(d) = p.parent() {
                    private_dir(d)?;
                }
                let f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(&p)?;
                f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                Some(Mutex::new(f))
            }
            None => None,
        };
        Ok(Book {
            log,
            recent: Mutex::default(),
            refused: Mutex::default(),
            pools: Mutex::default(),
        })
    }

    /// Name a GitHub App read pool: its calls (made under `id`) are kept out of the user's
    /// totals and shown under `pools.<owner>` instead, to every caller, without any token.
    pub(super) fn name_pool(&self, owner: &str, id: TokenId) {
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        pools.insert(owner.to_owned(), id);
    }

    /// The named pools, as (owner, id).
    fn pools(&self) -> Vec<(String, TokenId)> {
        let pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        pools.iter().map(|(o, id)| (o.clone(), *id)).collect()
    }

    /// `v` with `pools`: each named pool's [`totals`], when there is any pool.
    fn with_pools(v: Value, pools: &[(String, TokenId)], recent: &VecDeque<Entry>, now: u64) -> Value {
        if pools.is_empty() {
            return v;
        }
        let mut v = v;
        let mut by_owner = Map::new();
        for (owner, id) in pools {
            let id = *id;
            by_owner.insert(owner.clone(), totals(recent.iter().filter(|e| e.token == Some(id)), now));
        }
        v["pools"] = Value::Object(by_owner);
        v
    }

    /// Note a call refused to a caller that was not let in (a TCP caller without the key, or
    /// with a Host off the list). It never enters the last hour, so it is in no total; and it is
    /// written to the log at most once per [`REFUSED_EVERY`] seconds, as `e` with `refused`
    /// [`NOT_LET_IN`] and `times`: how many were refused since the last such line, this one
    /// included. So a caller without the key can neither fill the log nor write into what
    /// `/_cake/spend` says. (`refused` is always a reason, as the Budget layer writes it.)
    pub fn refused(&self, e: Entry) {
        let count = {
            let mut r = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
            r.count += 1;
            if r.last.is_some_and(|t| e.ts < t.saturating_add(REFUSED_EVERY)) {
                return;
            }
            r.last = Some(e.ts);
            std::mem::take(&mut r.count)
        };
        let (Some(f), Ok(mut line)) = (&self.log, serde_json::to_value(&e)) else {
            return;
        };
        line["refused"] = NOT_LET_IN.into();
        line["times"] = count.into();
        let mut f = f.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }

    /// Write one call: a line to the log (a write that fails is dropped; the call is not), and
    /// into the last hour.
    pub fn record(&self, e: Entry) {
        if let (Some(f), Ok(line)) = (&self.log, serde_json::to_string(&e)) {
            let mut f = f.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = f.write_all(format!("{line}\n").as_bytes());
        }
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let floor = e.ts.saturating_sub(WINDOW);
        while recent.front().is_some_and(|x| x.ts < floor) || recent.len() >= KEEP {
            recent.pop_front();
        }
        recent.push_back(e);
    }

    /// [`totals`] of the calls kept, as of `now`.
    /// A pool's calls are not the user's: they are left out, and shown under `pools`.
    pub fn totals(&self, now: u64) -> Value {
        let pools = self.pools();
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let user = recent
            .iter()
            .filter(|e| !e.token.is_some_and(|t| pools.iter().any(|(_, id)| *id == t)));
        let v = totals(user, now);
        Book::with_pools(v, &pools, &recent, now)
    }

    /// [`totals`] of only the calls made under `token`, as of `now`: what a caller of a
    /// passthrough stack is shown (and `pools`, as [`Book::totals`] shows them).
    pub fn totals_of(&self, token: TokenId, now: u64) -> Value {
        let pools = self.pools();
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let v = totals(recent.iter().filter(|e| e.token == Some(token)), now);
        Book::with_pools(v, &pools, &recent, now)
    }
}

/// The Spend layer: logs each call into a [`Book`] and answers [`SPEND_PATH`].
#[derive(Debug, Clone)]
pub struct SpendLayer {
    book: Arc<Book>,
}

impl SpendLayer {
    pub fn new(book: Arc<Book>) -> Self {
        SpendLayer { book }
    }
}

impl<S> Layer<S> for SpendLayer {
    type Service = Spend<S>;

    fn layer(&self, inner: S) -> Spend<S> {
        Spend {
            inner,
            book: self.book.clone(),
        }
    }
}

/// See [`SpendLayer`].
#[derive(Debug, Clone)]
pub struct Spend<S> {
    inner: S,
    book: Arc<Book>,
}

/// A small GraphQL request, read whole and handed on as the same bytes, with those bytes; any
/// other request as it came, with none. Spend reads the operation's name from them, Budget
/// tells one query from another by them, and Cache keeps the answer by them.
///
/// Small: a Content-Length of at most [`PEEK_LIMIT`], or no Content-Length (a streamed body, as
/// `gh api graphql --input -` sends) that ends within [`PEEK_LIMIT`]. A streamed body read whole
/// goes on with a Content-Length; one that runs past the limit goes on as it came (the part read,
/// then the rest), with none.
pub(super) async fn peek_graphql(
    req: Request<Body>,
) -> Result<(Request<Body>, Option<Bytes>), Response<Body>> {
    if req.method() != Method::POST || !req.uri().path().ends_with("/graphql") {
        return Ok((req, None));
    }
    let declared = req.headers().get(CONTENT_LENGTH).map(|v| {
        v.to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
    });
    match declared {
        // a length that says it is too big, or cannot be read: as it came
        Some(None) => return Ok((req, None)),
        Some(Some(n)) if n > PEEK_LIMIT => return Ok((req, None)),
        _ => {}
    }
    let (mut parts, mut body) = req.into_parts();
    let mut read = Vec::new();
    loop {
        match body.frame().await {
            None => break,
            Some(Err(e)) => {
                let why = format!("cake hub: the request body could not be read: {e}\n");
                return Err(refuse(StatusCode::BAD_REQUEST, why));
            }
            Some(Ok(frame)) => {
                // a trailer frame carries no data; a GraphQL body has none worth keeping
                let Ok(data) = frame.into_data() else { continue };
                read.extend_from_slice(&data);
                if read.len() as u64 > PEEK_LIMIT {
                    // past the limit: the part read, then the rest, as it streams
                    let head = Bytes::from(read);
                    let rest = Prefixed { head: Some(head), rest: body }.boxed_unsync();
                    return Ok((Request::from_parts(parts, rest), None));
                }
            }
        }
    }
    let bytes = Bytes::from(read);
    if declared.is_none() {
        // read whole: it goes on with its length, not chunked
        parts.headers.remove(http::header::TRANSFER_ENCODING);
        parts.headers.insert(CONTENT_LENGTH, http::HeaderValue::from(bytes.len()));
    }
    Ok((Request::from_parts(parts, full(bytes.clone())), Some(bytes)))
}

/// A body whose first bytes were already read: those, then the rest as it comes.
struct Prefixed {
    head: Option<Bytes>,
    rest: Body,
}

impl hyper::body::Body for Prefixed {
    type Data = Bytes;
    type Error = super::BoxError;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        if let Some(head) = self.head.take() {
            return Poll::Ready(Some(Ok(hyper::body::Frame::data(head))));
        }
        std::pin::Pin::new(&mut self.rest).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.head.is_none() && self.rest.is_end_stream()
    }
}

/// The inner service never fails (Forward answers every request, a 502 or 504 included), so
/// every call has a status to log.
impl<S> Service<Request<Body>> for Spend<S>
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

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        let book = self.book.clone();
        if req.uri().path() == SPEND_PATH {
            // in a passthrough stack the Budget names the asker's token: it sees its own calls only
            let totals = match req.extensions().get::<TokenId>() {
                Some(&token) => book.totals_of(token, now()),
                None => book.totals(now()),
            };
            return Box::pin(async move { Ok::<_, Infallible>(json_response(&totals)) });
        }
        // the service polled ready is the one that is called; a clone stays for the next call
        let ready = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, ready);
        // the inner call is boxed out here, so the async block below holds no generic `S` or
        // `S::Future` across an await: holding one costs it its `Send` proof ("implementation of
        // `Send` is not general enough", rustc #102211)
        let send: Box<dyn FnOnce(Request<Body>) -> BoxFuture<Result<Response<Body>, Infallible>> + Send> =
            Box::new(move |req: Request<Body>| -> BoxFuture<Result<Response<Body>, Infallible>> {
                Box::pin(inner.call(req))
            });
        Box::pin(async move {
            let started = Instant::now();
            let caller = req.extensions().get::<Caller>().cloned().unwrap_or_else(|| Caller {
                label: "unknown".into(),
                ..Caller::default()
            });
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let revalidating = req.extensions().get::<Revalidating>().is_some();
            let token = req.extensions().get::<TokenId>().copied();
            // a body that cannot be read is the hub's 400, logged like any other answer
            let (res, op) = match peek_graphql(req).await {
                Ok((req, body)) => match send(req).await {
                    Ok(res) => (res, body.as_deref().and_then(graphql_operation)),
                    Err(never) => match never {},
                },
                Err(refused) => (refused, None),
            };
            book.record(Entry {
                ts: now(),
                caller,
                method,
                path,
                op,
                status: res.status().as_u16(),
                from: answered_by(&res),
                rate: rate(res.headers()),
                ms: started.elapsed().as_millis() as u64,
                refused: None,
                cache: (revalidating && res.status() == StatusCode::NOT_MODIFIED).then(|| REVALIDATED.to_string()),
                token,
            });
            Ok::<_, Infallible>(res)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_query_or_mutation_gives_its_name() {
        assert_eq!(named_operation("query PullsAndChecks { viewer { login } }").as_deref(), Some("PullsAndChecks"));
        assert_eq!(
            named_operation("# a comment\n  mutation MarkReady($id: ID!) { x }").as_deref(),
            Some("MarkReady")
        );
        assert_eq!(named_operation("query\n\tQ_1($a:Int){x}").as_deref(), Some("Q_1"));
    }

    #[test]
    fn an_anonymous_operation_has_no_name() {
        assert_eq!(named_operation("{ viewer { login } }"), None);
        assert_eq!(named_operation("query { viewer { login } }"), None);
        assert_eq!(named_operation("query($n: Int) { x }"), None);
        assert_eq!(named_operation("queryX { x }"), None);
        assert_eq!(named_operation(""), None);
    }

    #[test]
    fn the_operation_name_field_wins_over_the_query_text() {
        let b = br#"{"query":"query A { x }","operationName":"B"}"#;
        assert_eq!(graphql_operation(b).as_deref(), Some("B"));
        let b = br#"{"query":"query A { x }","operationName":""}"#;
        assert_eq!(graphql_operation(b).as_deref(), Some("A"));
        assert_eq!(graphql_operation(br#"{"query":"{ x }"}"#), None);
        assert_eq!(graphql_operation(b"not json"), None);
    }

    #[test]
    fn the_rate_limit_headers_are_read_and_missing_ones_are_none() {
        let mut h = HeaderMap::new();
        h.insert("x-ratelimit-resource", "graphql".parse().unwrap());
        h.insert("x-ratelimit-limit", "5000".parse().unwrap());
        h.insert("x-ratelimit-remaining", "4321".parse().unwrap());
        h.insert("x-ratelimit-used", "679".parse().unwrap());
        h.insert("x-ratelimit-reset", "1797002411".parse().unwrap());
        assert_eq!(
            rate(&h),
            Rate {
                resource: Some("graphql".into()),
                limit: Some(5000),
                remaining: Some(4321),
                used: Some(679),
                reset: Some(1_797_002_411),
            }
        );
        h.insert("x-ratelimit-remaining", "lots".parse().unwrap());
        h.remove("x-ratelimit-resource");
        let r = rate(&h);
        assert_eq!((r.resource, r.remaining, r.limit), (None, None, Some(5000)));
    }

    fn entry(ts: u64, who: &str, resource: Option<&str>, remaining: Option<u64>) -> Entry {
        Entry {
            ts,
            caller: Caller {
                label: who.into(),
                ..Caller::default()
            },
            method: "GET".into(),
            path: "/user".into(),
            op: None,
            status: 200,
            from: BY_UPSTREAM,
            rate: Rate {
                resource: resource.map(str::to_string),
                remaining,
                ..Rate::default()
            },
            ms: 1,
            refused: None,
            cache: None,
            token: None,
        }
    }

    #[test]
    fn a_refused_call_counts_under_its_caller_and_not_as_a_call() {
        let now = 1_797_000_000;
        let mut reserve = entry(now - 20, "gh", Some("core"), Some(1500));
        reserve.refused = Some("reserve".into());
        let mut looped = entry(now - 10, "gh", None, None);
        looped.refused = Some("loop".into());
        let mut again = looped.clone();
        again.ts = now - 5;
        let es = [entry(now - 30, "gh", Some("core"), Some(1500)), reserve, looped, again];
        let t = totals(&es, now);
        assert_eq!(t["calls"], 1);
        assert_eq!(t["refused"], 3);
        assert_eq!(t["callers"]["gh"]["calls"], 1);
        assert_eq!(t["callers"]["gh"]["refused"], json!({"reserve": 1, "loop": 2}));
        assert_eq!(t["resources"]["core"]["calls"], 1);
        assert_eq!(serde_json::to_value(&es[1]).unwrap()["refused"], "reserve");
        assert!(serde_json::to_value(&es[0]).unwrap().get("refused").is_none(), "absent when sent");
    }

    #[test]
    fn totals_count_the_last_hour_per_caller_and_per_resource() {
        let now = 1_797_000_000;
        let es = [
            entry(now - 4000, "gh", Some("core"), Some(4999)), // over an hour ago: not counted
            entry(now - 100, "gh", Some("core"), Some(4000)),
            entry(now - 50, "fleet-watch", Some("core"), Some(3990)),
            entry(now - 40, "fleet-watch", Some("graphql"), Some(4800)),
            entry(now - 30, "gh", None, None),
        ];
        let t = totals(&es, now);
        assert_eq!(t["calls"], 4);
        assert_eq!(t["since"], now - 3600);
        assert_eq!(t["callers"]["gh"]["calls"], 2);
        assert_eq!(t["callers"]["gh"]["resources"], json!({"core": 1, "none": 1}));
        assert_eq!(t["callers"]["fleet-watch"]["resources"], json!({"core": 1, "graphql": 1}));
        assert_eq!(t["resources"]["core"]["calls"], 2);
        assert_eq!(t["resources"]["core"]["remaining"], 3990, "the last seen, not the first");
        assert_eq!(t["resources"]["graphql"]["remaining"], 4800);
        assert_eq!(t["resources"]["none"]["remaining"], Value::Null);
    }

    #[test]
    fn a_line_is_one_flat_json_object() {
        let mut e = entry(1_797_000_000, "gh", Some("core"), Some(4000));
        e.caller.pid = Some(42);
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["caller"], "gh");
        assert_eq!(v["pid"], 42);
        assert_eq!(v["resource"], "core");
        assert_eq!(v["remaining"], 4000);
        assert_eq!(v["path"], "/user");
        assert_eq!(v["status"], 200);
        assert_eq!(v["from"], "upstream");
    }

    #[test]
    fn the_log_is_made_0600_and_an_open_one_is_tightened() {
        use std::os::unix::fs::MetadataExt;
        fn mode(p: &Path) -> u32 {
            std::fs::metadata(p).unwrap().mode() & 0o777
        }
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("new/spend.jsonl");
        Book::open(Some(fresh.as_path())).unwrap();
        assert_eq!(mode(&fresh), 0o600);
        assert_eq!(mode(fresh.parent().unwrap()), 0o700);

        let old = dir.path().join("old/spend.jsonl");
        std::fs::create_dir(old.parent().unwrap()).unwrap();
        std::fs::set_permissions(old.parent().unwrap(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&old, "{}\n").unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).unwrap();
        Book::open(Some(old.as_path())).unwrap();
        assert_eq!(mode(&old), 0o600);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "{}\n", "appended to, never truncated");

        let open = dir.path().join("open/spend.jsonl");
        std::fs::create_dir(open.parent().unwrap()).unwrap();
        std::fs::set_permissions(open.parent().unwrap(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Book::open(Some(open.as_path())).is_err(), "a directory others may enter is refused");
        assert!(!open.exists(), "and nothing is made in it");
    }

    #[test]
    fn the_book_appends_lines_and_forgets_calls_older_than_the_hour() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("deeper/spend.jsonl");
        let book = Book::open(Some(log.as_path())).unwrap();
        book.record(entry(1_000, "old", Some("core"), Some(1)));
        book.record(entry(10_000, "gh", Some("core"), Some(2)));
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 2);
        let t = book.totals(10_000);
        assert_eq!(t["calls"], 1);
        assert!(t["callers"].get("old").is_none());
    }

    #[test]
    fn refusals_of_callers_not_let_in_are_counted_in_few_lines_and_never_in_the_totals() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("hub/spend.jsonl");
        let book = Book::open(Some(log.as_path())).unwrap();
        let t0 = 1_797_000_000;
        let refusal = |ts| Entry {
            status: 403,
            from: BY_HUB,
            ..entry(ts, "127.0.0.1", None, None)
        };
        book.refused(refusal(t0)); // written: the first
        book.refused(refusal(t0 + 1)); // within the minute: counted, not written
        book.refused(refusal(t0 + REFUSED_EVERY - 1));
        book.refused(refusal(t0 + REFUSED_EVERY)); // a minute on: written, with the three since
        let text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert_eq!(lines[0]["refused"], NOT_LET_IN);
        assert_eq!(lines[0]["times"], 1);
        assert_eq!(lines[0]["ts"], t0);
        assert_eq!(lines[1]["refused"], NOT_LET_IN);
        assert_eq!(lines[1]["times"], 3);
        assert_eq!(lines[1]["caller"], "127.0.0.1");
        assert_eq!(lines[1]["status"], 403);
        assert_eq!(book.totals(t0 + REFUSED_EVERY)["calls"], 0, "no refusal is in the totals");
    }
}
