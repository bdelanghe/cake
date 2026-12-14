//! Cache: answers repeat reads without spending GitHub's hourly limit. In memory, per process,
//! bounded; nothing is written to disk.
//!
//! - **REST.** The 200 of a `GET` that carried an `ETag` (else a `Last-Modified`) is kept: its
//!   status, headers and body. It is kept per token, path with its query, and the request
//!   headers an answer depends on (`Accept`, `Accept-Encoding`, `X-Github-Api-Version`, and any
//!   other the answer's `Vary` names). The same `GET` again goes on with `If-None-Match` (else
//!   `If-Modified-Since`). GitHub's 304 costs nothing against the rate limit, and the caller gets
//!   the kept 200, with the 304's own headers (the fresh `x-ratelimit-*` among them) laid over
//!   it. Every repeat is still asked of GitHub, so nothing is answered stale. A caller that sends
//!   its own conditional headers (`If-None-Match`, `If-Modified-Since`, `If-Match`,
//!   `If-Unmodified-Since`, `If-Range`, `Range`) passes through untouched.
//! - **GraphQL.** A `POST …/graphql` has no ETag. A background caller's query (Who's
//!   [`Caller::kind`]) is answered from what the same token got for the same query, variables,
//!   operation name and request headers (all but who is calling, how the body is framed, and
//!   `Accept-Encoding`: `graphql_keyed`) less than the TTL ago (300 seconds unless told
//!   otherwise), with an `Age` and without the `Date`, `x-ratelimit-*` and request id of the
//!   moment it was fetched. Only a document that does not say `mutation` or `subscription`
//!   anywhere is a query here ([`is_query`]), and only an answer with `data` and no `errors` is
//!   kept. Such a query goes to GitHub without the caller's `Accept-Encoding`, so the answer
//!   comes plain, can be read for errors, and is given to every caller plain. A key run's query
//!   always goes to GitHub as it came and its answer is not kept.
//! - **Writes.** A request that may write (anything but a `GET` or `HEAD`, and of GraphQL anything
//!   but a query the cache could read whole: a mutation, from any caller) drops every kept
//!   GraphQL answer when it is sent and again when it is done, whatever its answer. A query sent
//!   before a write is done is not kept, so a read after a write never gets the state from
//!   before it. REST needs none of this: every repeat is revalidated.
//! - **Never kept.** Anything but a `GET` (and those GraphQL queries); `GET /rate_limit`; uploads;
//!   a request that says `Cache-Control: no-store` or `no-cache`; an answer that is not a 200,
//!   says `Cache-Control: no-store`, sets a cookie, says `Vary: *`, or whose body is over
//!   [`BODY_MAX`]. `Cache-Control: private` answers are kept, because everything is kept per
//!   token: an answer is only ever given back under the token it was fetched with. A 304 to the
//!   cache's own request that says `no-store`, sets a cookie, changes the `Vary`, or has another
//!   ETag than the one sent still gives its caller the kept 200, but drops it; and a 304 that
//!   arrives after another request kept a newer 200 does not put the older one back.
//! - **The token.** Answers are kept by a keyed hash of the token Forward sends under (not the
//!   caller's, which Forward drops). A stack that passes each caller's own token on
//!   ([`super::passthrough_stack`]) keeps them by a keyed hash of the request's `Authorization`
//!   instead ([`CacheLayer::per_caller`]), so one caller is never given what another's token
//!   fetched. The token itself is never kept here.
//! - **Bounds.** At most [`ENTRIES`] REST answers and as many GraphQL answers, each table at
//!   most [`BYTES_MAX`] in all; the least recently used goes first. A GraphQL answer past its TTL
//!   is not given as fresh, but stays until it is pushed out, for serve-stale.
//! - **Serve-stale.** A background read (a REST `GET` the cache keeps, or a GraphQL query it
//!   keeps; never a write or a mutation, never a key run's) that cannot be answered fresh gets
//!   the last good copy kept for its key, under the same token, at most `stale_max` old
//!   ([`STALE_MAX`], 24 hours, unless told otherwise), in place of a refusal:
//!   - when the Budget would refuse it at the reserve (reason `reserve`); or
//!   - when GitHub answers it with a rate limit: a 429, or a 403 that says `x-ratelimit-remaining:
//!     0` (primary) or has a `Retry-After` (secondary). Any other 403 is GitHub's answer and goes
//!     back as it came. The body is not read to tell (reason `rate-limited`).
//!
//!   The copy keeps its own status, body and ETag, with [`STALE_HEADER`] (when it was fetched,
//!   Unix seconds), [`STALE_REASON_HEADER`], `Warning: 110 - "Response is Stale"`, an `Age`, and
//!   [`CACHE_HEADER`] `stale`. Its old `x-ratelimit-*` are dropped; on a rate limit, the 429's
//!   own are laid over it, so the Budget above learns the pool is empty. Each is written into the
//!   spend [`Book`] with `cache: "stale:reserve"` or `"stale:rate-limited"`. With no copy, the
//!   caller gets what it got before: the Budget's 429, or GitHub's answer. Every write still
//!   drops the kept GraphQL answers, so right after one there is no GraphQL copy to give.
//!
//!   Where it lives: the Budget refuses before the Cache sees a request, so the Budget cannot
//!   refuse outright and still let the Cache answer. It marks the read it would refuse
//!   ([`AtReserve`]) and calls on; the Cache, before anything else, answers such a request from
//!   its copy or with an empty answer marked [`NoStale`], and never sends it on. On `NoStale`
//!   the Budget refuses as before, with its own message and spend line. So the refusal stays
//!   the Budget's, the copies stay the Cache's, no layer gains a constructor argument, and a
//!   request the Budget would refuse never reaches GitHub whatever the cache is set to.
//!
//! Where it sits: below Budget, so a refusal still comes first and loops are counted before the
//! cache answers; above Spend, so a 304 is logged (with `cache: "revalidated"`) as the call it
//! was, and a GraphQL answer from the cache never reaches Spend or Forward. The cache writes that
//! one into the spend [`Book`] itself, with `cache: "ttl"`. Its counts are added to
//! `/_cake/spend` as `cache`.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::convert::Infallible;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{
    ACCEPT, ACCEPT_ENCODING, AGE, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, ETAG, HOST, IF_MATCH,
    IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE, LAST_MODIFIED, RANGE, RETRY_AFTER,
    SET_COOKIE, VARY, WARNING,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use serde_json::{Value, json};
use tower_layer::Layer;
use tokio::sync::OwnedMutexGuard;
use tower_service::Service;

use super::budget::RATE_LIMIT_PATH;
use super::forward::strip_hop_by_hop;
use super::pool::PoolAuth;
use super::spend::{BY_HUB, Book, Entry, Rate, SPEND_PATH, graphql_operation, peek_graphql};
use super::who::{CALLER_HEADER, Caller, KIND_HEADER};
use super::{Body, BoxError, BoxFuture, full, json_response, now};
use crate::reserve::Caller as Kind;

/// The header the hub puts on an answer it gave from the cache: [`REVALIDATED`] or [`TTL_HIT`].
pub const CACHE_HEADER: &str = "x-cake-cache";

/// A kept 200 given back on GitHub's 304: the `cache` of its spend line, and of [`CACHE_HEADER`].
pub const REVALIDATED: &str = "revalidated";

/// A GraphQL answer given from the cache, never sent: the `cache` of its spend line, and of
/// [`CACHE_HEADER`].
pub const TTL_HIT: &str = "ttl";

/// How long a background caller's GraphQL answer is given again, unless told otherwise.
pub const GRAPHQL_TTL: Duration = Duration::from_secs(300);

/// A kept answer given in place of a refusal: the `cache` of [`CACHE_HEADER`].
pub const STALE: &str = "stale";

/// The header on a stale answer: when the copy was fetched, Unix seconds.
pub const STALE_HEADER: &str = "x-cake-stale";

/// The header on a stale answer: why it was given, [`RESERVE`] or [`RATE_LIMITED`].
pub const STALE_REASON_HEADER: &str = "x-cake-stale-reason";

/// A stale answer given because the Budget would refuse the read at the reserve.
pub const RESERVE: &str = "reserve";

/// A stale answer given because GitHub answered the read with a rate limit.
pub const RATE_LIMITED: &str = "rate-limited";

/// How old a kept answer may be and still be given stale, unless told otherwise.
pub const STALE_MAX: Duration = Duration::from_secs(24 * 3600);

/// How many answers each table keeps.
pub const ENTRIES: usize = 200;

/// The largest body kept.
pub const BODY_MAX: usize = 1024 * 1024;

/// The most each table keeps in all: bodies, headers and paths.
pub const BYTES_MAX: usize = 32 * 1024 * 1024;

/// How the cache is set: `--no-cache` turns it off, `--graphql-ttl` sets the TTL (0 turns the
/// GraphQL cache off), `--stale-max` how old a copy may be given stale (0 turns serve-stale off).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheOptions {
    pub on: bool,
    pub graphql_ttl: Duration,
    pub entries: usize,
    pub body_max: usize,
    pub bytes_max: usize,
    pub stale_max: Duration,
}

impl Default for CacheOptions {
    fn default() -> Self {
        CacheOptions {
            on: true,
            graphql_ttl: GRAPHQL_TTL,
            entries: ENTRIES,
            body_max: BODY_MAX,
            bytes_max: BYTES_MAX,
            stale_max: STALE_MAX,
        }
    }
}

impl CacheOptions {
    /// Nothing cached: every request goes on as it came.
    pub fn off() -> Self {
        CacheOptions {
            on: false,
            ..CacheOptions::default()
        }
    }
}

/// Put on a request the cache sent on with its own `If-None-Match` or `If-Modified-Since`, so
/// Spend can mark the 304 that comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revalidating;

/// Put on a background read by the Budget when it would refuse it at the reserve: the Cache
/// answers it from a kept copy, or with [`NoStale`], and never sends it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtReserve;

/// Put on the Cache's empty answer to an [`AtReserve`] request it has no copy for: the Budget
/// refuses it then, as it would have. Never sent on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoStale;

/// Whether GitHub's answer is a rate limit, by its head alone: a 429, or a 403 that says no
/// requests are left (primary) or asks to wait (`Retry-After`: secondary).
fn rate_limited(res: &Response<Body>) -> bool {
    let h = res.headers();
    let none_left = h
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0");
    res.status() == StatusCode::TOO_MANY_REQUESTS
        || (res.status() == StatusCode::FORBIDDEN && (none_left || h.contains_key(RETRY_AFTER)))
}

/// Whether a GraphQL answer's body is GitHub's rate limit said inside a 200: an error of type
/// `RATE_LIMITED`, or one whose message says the rate limit is already exceeded.
fn graphql_rate_limited(body: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let said = |e: &Value| {
        e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED")
            || e.get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.to_ascii_lowercase().contains("rate limit already exceeded"))
    };
    v.get("errors").and_then(Value::as_array).is_some_and(|es| es.iter().any(said))
}

/// A 200's body read ahead, up to `max` bytes, to look in it before it is passed on: the
/// answer as it was (what was read, then the rest still to come) and the body, when it was all
/// read within `max`.
async fn read_ahead(res: Response<Body>, max: usize) -> (Response<Body>, Option<Bytes>) {
    let (parts, mut body) = res.into_parts();
    let mut frames = std::collections::VecDeque::new();
    let mut seen = Vec::new();
    let mut whole = false;
    loop {
        match body.frame().await {
            Some(Ok(frame)) => {
                let over = frame.data_ref().is_some_and(|d| {
                    seen.extend_from_slice(d);
                    seen.len() > max
                });
                frames.push_back(Ok(frame));
                if over {
                    break;
                }
            }
            Some(Err(e)) => {
                frames.push_back(Err(e));
                break;
            }
            None => {
                whole = true;
                break;
            }
        }
    }
    let rest = (!whole).then_some(body);
    let failed = frames.back().is_some_and(|f| f.is_err());
    let read = (whole && !failed).then(|| Bytes::from(seen));
    (Response::from_parts(parts, ReadAhead { frames, rest }.boxed_unsync()), read)
}

/// A body some of which was read ahead: those frames first, then the rest.
struct ReadAhead {
    frames: std::collections::VecDeque<Result<Frame<Bytes>, BoxError>>,
    rest: Option<Body>,
}

impl HttpBody for ReadAhead {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if let Some(f) = this.frames.pop_front() {
            if f.is_err() {
                this.rest = None;
            }
            return Poll::Ready(Some(f));
        }
        match this.rest.as_mut() {
            Some(rest) => Pin::new(rest).poll_frame(cx),
            None => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.frames.is_empty() && self.rest.as_ref().is_none_or(|r| r.is_end_stream())
    }
}

/// Whether a GraphQL document is only queries: none of its top-level definitions (outside every
/// `{ … }`, string and comment) begins with `mutation` or `subscription`. A field or argument
/// named so (`viewerSubscription`, `mutationType`) is inside a selection, so it is still a query.
/// A document that cannot be read through (an unclosed string or brace) is not.
pub fn is_query(document: &str) -> bool {
    let Some(text) = normalize(document) else {
        return false;
    };
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut word = String::new();
    let mut at_definition = true;
    for c in text.chars() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        if depth == 0 && (c.is_alphanumeric() || c == '_') {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            if at_definition && (word == "mutation" || word == "subscription") {
                return false;
            }
            at_definition = false;
            word.clear();
        }
        match c {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    at_definition = true;
                }
            }
            _ => {}
        }
    }
    !(at_definition && (word == "mutation" || word == "subscription"))
}

/// A GraphQL document as the cache keys it: comments dropped, and every run of whitespace and
/// commas (both insignificant in GraphQL) outside a string made one space, none at either end
/// or next to punctuation. Two documents that differ only so ask the same. None when a string
/// does not end (a block string `"""…"""` is read as strings too: its text is kept as it came).
pub fn normalize(document: &str) -> Option<String> {
    let mut out = String::with_capacity(document.len());
    let mut chars = document.chars().peekable();
    let mut gap = false;
    let punct = |c: char| "{}()[]:=@$!|&.".contains(c);
    while let Some(c) = chars.next() {
        match c {
            '#' => {
                while chars.next_if(|&n| n != '\n' && n != '\r').is_some() {}
                gap = true;
            }
            c if c.is_whitespace() || c == ',' || c == '\u{feff}' => gap = true,
            '"' => {
                if gap && !out.is_empty() && !out.ends_with(punct) {
                    out.push(' ');
                }
                gap = false;
                out.push('"');
                let mut escaped = false;
                loop {
                    let s = chars.next()?;
                    out.push(s);
                    match s {
                        _ if escaped => escaped = false,
                        '\\' => escaped = true,
                        '"' => break,
                        _ => {}
                    }
                }
            }
            c => {
                if gap && !out.is_empty() && !punct(c) && !out.ends_with(punct) {
                    out.push(' ');
                }
                gap = false;
                out.push(c);
            }
        }
    }
    Some(out)
}

fn version_header() -> HeaderName {
    HeaderName::from_static("x-github-api-version")
}

/// The request headers a REST answer is kept by. Any other header that changes the answer
/// changes its ETag too, so the revalidation gets the new answer.
fn keyed(h: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    let mut by = vec![];
    for n in [ACCEPT, ACCEPT_ENCODING, version_header()] {
        for v in h.get_all(&n) {
            by.push((n.clone(), v.clone()));
        }
    }
    by
}

/// Request headers that never change a GraphQL answer, or that the cache sees to itself: the
/// token (its hash is in the key), who is calling and with what, how the body is framed, and
/// `Accept-Encoding` (dropped before a query that may be kept is sent).
const GRAPHQL_UNKEYED: [&str; 8] = [
    "authorization",
    "user-agent",
    CALLER_HEADER,
    KIND_HEADER,
    "content-length",
    "content-type",
    "host",
    "accept-encoding",
];

/// The request headers a GraphQL answer is kept by: all of them (`X-Github-Next-Global-ID`,
/// `GraphQL-Features`, `Time-Zone`, `Accept`, and any other that may change the answer, which
/// is never revalidated) but [`GRAPHQL_UNKEYED`] and hop-by-hop ones. In name order, so the order
/// a caller sent them in does not matter.
fn graphql_keyed(h: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    let mut h = h.clone();
    strip_hop_by_hop(&mut h);
    let mut by: Vec<(HeaderName, HeaderValue)> = h
        .iter()
        .filter(|(n, _)| !GRAPHQL_UNKEYED.contains(&n.as_str()))
        .map(|(n, v)| (n.clone(), v.clone()))
        .collect();
    // stable: a header's values stay in the order they came
    by.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    by
}

/// Whether a `Cache-Control` header says `directive` (with or without a value).
fn says(h: &HeaderMap, directive: &str) -> bool {
    h.get_all(CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|d| d.split('=').next().is_some_and(|n| n.trim().eq_ignore_ascii_case(directive)))
}

fn content_length(h: &HeaderMap) -> Option<u64> {
    h.get(CONTENT_LENGTH)?.to_str().ok()?.trim().parse().ok()
}

/// The request headers an answer varies on, by its `Vary`, but `Authorization` (the token is in
/// the key already); none for `Vary: *` or one that cannot be read, which is kept for no one.
fn vary_names(h: &HeaderMap) -> Option<Vec<HeaderName>> {
    let mut names = vec![];
    for v in h.get_all(VARY).iter() {
        let v = v.to_str().ok()?;
        for n in v.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            if n == "*" {
                return None;
            }
            let n = HeaderName::from_bytes(n.as_bytes()).ok()?;
            if n != AUTHORIZATION && !names.contains(&n) {
                names.push(n);
            }
        }
    }
    Some(names)
}

/// The conditional header to send next time, and its value: `If-None-Match` with the ETag, else
/// `If-Modified-Since` with the Last-Modified.
fn validator(h: &HeaderMap) -> Option<(HeaderName, HeaderValue)> {
    if let Some(e) = h.get(ETAG) {
        return Some((IF_NONE_MATCH, e.clone()));
    }
    h.get(LAST_MODIFIED).map(|l| (IF_MODIFIED_SINCE, l.clone()))
}

/// Whether an answer may be kept, as far as its head says: a 200, no `no-store`, no cookie, not
/// `Vary: *`, and not declared over `body_max`.
fn keepable(res: &Response<Body>, body_max: usize) -> bool {
    let h = res.headers();
    res.status() == StatusCode::OK
        && !says(h, "no-store")
        && !h.contains_key(SET_COOKIE)
        && vary_names(h).is_some()
        && content_length(h).is_none_or(|n| n <= body_max as u64)
}

/// Headers that describe a body, which a 304 has none of: kept from the 200.
fn describes_body(n: &HeaderName) -> bool {
    matches!(
        n.as_str(),
        "content-length" | "content-type" | "content-encoding" | "content-range" | "transfer-encoding"
    )
}

/// The kept headers with a 304's laid over them.
fn merged(kept: &HeaderMap, fresh: &HeaderMap) -> HeaderMap {
    let mut h = kept.clone();
    for name in fresh.keys() {
        if describes_body(name) {
            continue;
        }
        h.remove(name);
        for v in fresh.get_all(name) {
            h.append(name.clone(), v.clone());
        }
    }
    h
}

/// A GraphQL answer's headers less those true only of the moment it was sent, so a replay does
/// not carry them stale: `Date` (the hub's server sets its own), GitHub's `x-ratelimit-*` numbers
/// and its request id.
fn unstamped(mut h: HeaderMap) -> HeaderMap {
    let stale: Vec<HeaderName> = h
        .keys()
        .filter(|n| matches!(n.as_str(), "date" | "x-github-request-id") || n.as_str().starts_with("x-ratelimit-"))
        .cloned()
        .collect();
    for n in stale {
        h.remove(n);
    }
    h
}

/// An ETag without its weak mark, for a weak comparison.
fn opaque(etag: &HeaderValue) -> &[u8] {
    let b = etag.as_bytes();
    b.strip_prefix(b"W/").unwrap_or(b)
}

/// Whether the kept answer may stay kept after the 304 `fresh` to the cache's own conditional
/// request: the 304 does not say `no-store`, sets no cookie, varies on what the kept answer did
/// (when it says), and has the ETag that was sent (when it has one; weakly compared). Otherwise
/// the validator and the body could part.
fn revalidates(held: &Kept, fresh: &HeaderMap) -> bool {
    if says(fresh, "no-store") || fresh.contains_key(SET_COOKIE) {
        return false;
    }
    if fresh.contains_key(VARY) {
        let Some(names) = vary_names(fresh) else {
            return false;
        };
        let same = names.len() == held.vary.len() && names.iter().all(|n| held.vary.iter().any(|(k, _)| k == n));
        if !same {
            return false;
        }
    }
    match (&held.validator, fresh.get(ETAG)) {
        (Some((sent_as, sent)), Some(etag)) if *sent_as == IF_NONE_MATCH => opaque(sent) == opaque(etag),
        _ => true,
    }
}

/// A 200 the hub gives from the cache: these headers, this body, and [`CACHE_HEADER`].
fn replay(body: Bytes, headers: HeaderMap, mark: &'static str) -> Response<Body> {
    let mut r = Response::new(full(body));
    *r.headers_mut() = headers;
    r.headers_mut()
        .insert(HeaderName::from_static(CACHE_HEADER), HeaderValue::from_static(mark));
    r
}

/// What a stale answer's spend line says of the request it answered.
struct Asker {
    caller: Caller,
    method: Method,
    path: String,
    token: Option<TokenId>,
}

impl Asker {
    fn of(req: &Request<Body>) -> Asker {
        Asker {
            caller: req.extensions().get::<Caller>().cloned().unwrap_or_else(|| Caller {
                label: "unknown".into(),
                ..Caller::default()
            }),
            method: req.method().clone(),
            path: req.uri().path().to_string(),
            token: req.extensions().get::<TokenId>().copied(),
        }
    }
}

/// `kept` given in place of a refusal, for `reason` ([`RESERVE`] or [`RATE_LIMITED`]), and
/// written into `book` as `asker`'s (`op`: the GraphQL operation). Its own status, body and
/// ETag; its old stamps dropped and, from `over` (GitHub's rate-limit answer), the fresh
/// `x-ratelimit-*` laid on; marked stale ([`STALE_HEADER`], [`STALE_REASON_HEADER`], `Warning`,
/// `Age`).
fn stale_answer(
    book: &Book,
    asker: Asker,
    op: Option<String>,
    kept: &Kept,
    reason: &'static str,
    over: Option<&HeaderMap>,
) -> Response<Body> {
    book.record(Entry {
        ts: now(),
        caller: asker.caller,
        method: asker.method.to_string(),
        path: asker.path,
        op,
        status: StatusCode::OK.as_u16(),
        from: BY_HUB,
        rate: Rate::default(),
        ms: 0,
        refused: None,
        cache: Some(format!("{STALE}:{reason}")),
        token: asker.token,
    });
    let mut headers = unstamped(kept.headers.clone());
    for (n, v) in over.into_iter().flat_map(|h| h.iter()) {
        if n.as_str().starts_with("x-ratelimit-") {
            headers.append(n.clone(), v.clone());
        }
    }
    let age = kept.at.elapsed().as_secs();
    let mut r = replay(kept.body.clone(), headers, STALE);
    let h = r.headers_mut();
    h.insert(HeaderName::from_static(STALE_HEADER), HeaderValue::from(now().saturating_sub(age)));
    h.insert(HeaderName::from_static(STALE_REASON_HEADER), HeaderValue::from_static(reason));
    h.insert(WARNING, HeaderValue::from_static("110 - \"Response is Stale\""));
    h.insert(AGE, HeaderValue::from(age));
    r
}

/// The Cache's answer to an [`AtReserve`] request it has no copy for: empty, marked [`NoStale`].
fn no_stale() -> Response<Body> {
    let mut r = Response::new(full(Bytes::new()));
    r.extensions_mut().insert(NoStale);
    r
}

/// What an answer is kept by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    /// the keyed hash of the token
    token: u64,
    /// REST: the path and query; GraphQL: the path
    target: String,
    /// REST: [`keyed`]; GraphQL: [`graphql_keyed`]
    headers: Vec<(HeaderName, HeaderValue)>,
    /// GraphQL: the keyed hash of the query, variables and operation name
    document: Option<u64>,
}

/// One kept answer.
#[derive(Debug)]
struct Kept {
    headers: HeaderMap,
    body: Bytes,
    /// the headers the answer's `Vary` names, as the request that fetched it sent them
    vary: Vec<(HeaderName, Option<HeaderValue>)>,
    /// REST: the conditional header to send, and its value
    validator: Option<(HeaderName, HeaderValue)>,
    /// when it was fetched (the GraphQL TTL counts from here)
    at: Instant,
}

impl Kept {
    fn varies_from(&self, asked: &HeaderMap) -> bool {
        self.vary.iter().any(|(n, v)| asked.get(n) != v.as_ref())
    }

    fn size(&self, key: &Key) -> usize {
        let headers: usize = self.headers.iter().map(|(n, v)| n.as_str().len() + v.len()).sum();
        self.body.len() + headers + key.target.len()
    }
}

/// A map that keeps at most `max_entries` values and `max_bytes` bytes, dropping the least
/// recently used first. Small (hundreds), so the oldest is found by a scan.
#[derive(Debug)]
struct Lru<K, V> {
    map: HashMap<K, (V, u64, usize)>,
    tick: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Hash + Eq + Clone, V: Clone> Lru<K, V> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Lru {
            map: HashMap::new(),
            tick: 0,
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    fn get(&mut self, k: &K) -> Option<V> {
        self.tick += 1;
        let tick = self.tick;
        let slot = self.map.get_mut(k)?;
        slot.1 = tick;
        Some(slot.0.clone())
    }

    /// The value under `k`, without making it recently used.
    fn peek(&self, k: &K) -> Option<&V> {
        self.map.get(k).map(|slot| &slot.0)
    }

    fn remove(&mut self, k: &K) {
        if let Some((_, _, size)) = self.map.remove(k) {
            self.bytes -= size;
        }
    }

    /// Keep `v` under `k`, making room; false when it can never fit.
    fn put(&mut self, k: K, v: V, size: usize) -> bool {
        self.remove(&k);
        if self.max_entries == 0 || size > self.max_bytes {
            return false;
        }
        while self.map.len() >= self.max_entries || self.bytes + size > self.max_bytes {
            let Some(oldest) = self.map.iter().min_by_key(|(_, s)| s.1).map(|(k, _)| k.clone()) else {
                break;
            };
            self.remove(&oldest);
        }
        self.tick += 1;
        self.bytes += size;
        self.map.insert(k, (v, self.tick, size));
        true
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }
}

#[derive(Debug)]
struct Tables {
    rest: Lru<Key, Arc<Kept>>,
    graphql: Lru<Key, Arc<Kept>>,
    /// moves on at each start and end of a request that may write; a GraphQL answer is kept only
    /// when it has not moved since its query was sent
    generation: u64,
    /// 304s answered with a kept 200
    revalidated: u64,
    /// GraphQL queries answered from the cache
    ttl_hits: u64,
    /// of those, the ones that waited for the same query in flight rather than send it again
    coalesced: u64,
}

/// The token a request in a passthrough stack carries, as the hub knows it: the cache's keyed
/// hash of its `Authorization` (none is one identity too). The Budget layer sets it on each
/// request as an extension; the Budget keeps each one's pools apart, and `/_cake/spend` shows a
/// caller only the calls made under its own. A token-holding hub sets none. Its `Debug` hides the
/// hash, and it is never written to the log.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenId(u64);

impl TokenId {
    /// The identity of the hub's App pool for `owner` ([`super::pool`]), the same in any case:
    /// its own, apart from every token's.
    pub(super) fn pool(owner: &str) -> TokenId {
        let mut h = DefaultHasher::new();
        ("pool", owner.to_ascii_lowercase()).hash(&mut h);
        TokenId(h.finish())
    }
}

impl std::fmt::Debug for TokenId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenId(..)")
    }
}

/// What the cache keeps, shared by every connection.
#[derive(Debug)]
pub struct CacheStore {
    o: CacheOptions,
    /// keys the token and GraphQL document hashes; new for each process
    hasher: RandomState,
    tables: Mutex<Tables>,
    /// the background GraphQL queries on their way to GitHub now, by key: a gate the one that
    /// sent it holds until its answer has been kept (or not), so the same query asked meanwhile
    /// waits for that answer instead of being sent again
    flights: Mutex<HashMap<Key, Weak<tokio::sync::Mutex<()>>>>,
}

/// What [`CacheStore::board`] gives: lead (send it, holding the gate until the answer is kept),
/// or follow (wait for the gate, then look again).
enum Flight {
    Lead(OwnedMutexGuard<()>),
    Follow(Arc<tokio::sync::Mutex<()>>),
}

/// Past this many flights recorded, the finished ones are dropped at the next new one.
const FLIGHTS_PRUNE: usize = 64;

impl CacheStore {
    pub fn new(o: CacheOptions) -> Self {
        CacheStore {
            o,
            hasher: RandomState::new(),
            tables: Mutex::new(Tables {
                rest: Lru::new(o.entries, o.bytes_max),
                graphql: Lru::new(o.entries, o.bytes_max),
                generation: 0,
                revalidated: 0,
                ttl_hits: 0,
                coalesced: 0,
            }),
            flights: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Join the flight of `key`: follow one in the air, else lead a new one.
    fn board(&self, key: &Key) -> Flight {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(gate) = flights.get(key).and_then(Weak::upgrade) {
            return Flight::Follow(gate);
        }
        if flights.len() >= FLIGHTS_PRUNE {
            flights.retain(|_, w| w.strong_count() > 0);
        }
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        flights.insert(key.clone(), Arc::downgrade(&gate));
        // new, so no one else holds it
        Flight::Lead(gate.try_lock_owned().expect("a new gate is free"))
    }

    /// A query that waited for another's answer and was given it.
    fn followed(&self) {
        self.lock().coalesced += 1;
    }

    /// What a token is known by here: a hash keyed for this process only.
    fn identity(&self, token: Option<&str>) -> u64 {
        let mut h = self.hasher.build_hasher();
        token.hash(&mut h);
        h.finish()
    }

    /// What the token a request carries is known by here: a hash, keyed for this process only,
    /// of every `Authorization` it sends (none is one identity too, the anonymous one).
    fn caller_identity(&self, h: &HeaderMap) -> u64 {
        let auth: Vec<&[u8]> = h.get_all(AUTHORIZATION).iter().map(HeaderValue::as_bytes).collect();
        let mut s = self.hasher.build_hasher();
        ("caller", auth).hash(&mut s);
        s.finish()
    }

    /// The same identity, as the Budget and Spend layers of a passthrough stack know a caller by
    /// it ([`super::passthrough_stack`]).
    pub(super) fn token_id(&self, h: &HeaderMap) -> TokenId {
        TokenId(self.caller_identity(h))
    }

    /// The kept answer for `key`, when the request `asked` matches what it varies on (and, for
    /// GraphQL, it is younger than the TTL at `at`).
    fn lookup(&self, graphql: bool, key: &Key, asked: &HeaderMap, at: Instant) -> Option<Arc<Kept>> {
        let mut guard = self.lock();
        let t = &mut *guard;
        let table = if graphql { &mut t.graphql } else { &mut t.rest };
        let kept = table.get(key)?;
        // past its TTL it is not given fresh, but is kept for serve-stale until it is pushed out
        if graphql && at.saturating_duration_since(kept.at) >= self.o.graphql_ttl {
            return None;
        }
        if kept.varies_from(asked) {
            return None;
        }
        if graphql {
            t.ttl_hits += 1;
        }
        Some(kept)
    }

    /// The kept answer for `key` that may be given stale: one that matches what the request
    /// `asked` varies on, and is at most `stale_max` old at `at`, whatever the GraphQL TTL.
    fn stale(&self, graphql: bool, key: &Key, asked: &HeaderMap, at: Instant) -> Option<Arc<Kept>> {
        if self.o.stale_max.is_zero() {
            return None;
        }
        let t = self.lock();
        let table = if graphql { &t.graphql } else { &t.rest };
        let kept = table.peek(key)?.clone();
        (at.saturating_duration_since(kept.at) <= self.o.stale_max && !kept.varies_from(asked)).then_some(kept)
    }

    fn put(&self, graphql: bool, key: Key, kept: Kept) {
        let size = kept.size(&key);
        let mut guard = self.lock();
        let t = &mut *guard;
        let table = if graphql { &mut t.graphql } else { &mut t.rest };
        table.put(key, Arc::new(kept), size);
    }

    fn forget(&self, key: &Key) {
        self.lock().rest.remove(key);
    }

    /// Keep a REST answer a 304 revalidated, unless what is kept under `key` now is newer than
    /// the answer it revalidated, fetched at `held_at` (another request's 200 got there first).
    fn put_revalidated(&self, key: Key, kept: Kept, held_at: Instant) {
        let size = kept.size(&key);
        let mut t = self.lock();
        if t.rest.peek(&key).is_some_and(|now| now.at > held_at) {
            return;
        }
        t.rest.put(key, Arc::new(kept), size);
    }

    /// A write may have gone through, or be going: every kept GraphQL answer may be stale. Drops
    /// them all and moves the generation on, so an answer to a query sent before now is not kept.
    fn wrote(&self) {
        let mut t = self.lock();
        t.graphql.clear();
        t.generation += 1;
    }

    /// The generation to send a GraphQL query under; see [`CacheStore::keep_graphql`].
    fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Keep a GraphQL answer, unless a write started or ended since its query was sent under
    /// generation `since`.
    fn keep_graphql(&self, since: u64, key: Key, kept: Kept) {
        let size = kept.size(&key);
        let mut t = self.lock();
        if t.generation == since {
            t.graphql.put(key, Arc::new(kept), size);
        }
    }

    /// Counts, for `/_cake/spend`.
    pub fn counts(&self) -> Value {
        let t = self.lock();
        json!({
            "rest": {"kept": t.rest.len(), "bytes": t.rest.bytes, "revalidated": t.revalidated},
            "graphql": {
                "kept": t.graphql.len(),
                "bytes": t.graphql.bytes,
                "hits": t.ttl_hits,
                "coalesced": t.coalesced,
                "ttl": self.o.graphql_ttl.as_secs(),
            },
        })
    }

    /// The key of a background GraphQL query, `v` its body ([`graphql_query`]).
    fn graphql_key(&self, token: u64, req: &Request<Body>, v: &Value) -> Key {
        let query = v.get("query").and_then(Value::as_str).unwrap_or("");
        // the same query however it is spaced or commented; variables as serde_json writes a Map
        // (its keys sorted), so their order does not matter either
        let normal = normalize(query);
        let query = normal.as_deref().unwrap_or(query);
        let variables = v
            .get("variables")
            .filter(|x| !x.is_null())
            .map(Value::to_string)
            .unwrap_or_default();
        let op = v.get("operationName").and_then(Value::as_str).unwrap_or("");
        let mut h = self.hasher.build_hasher();
        (query, variables.as_str(), op).hash(&mut h);
        Key {
            token,
            target: req.uri().path().to_string(),
            headers: graphql_keyed(req.headers()),
            document: Some(h.finish()),
        }
    }

    /// GitHub's answer to a REST GET: the kept 200 for a 304 to the cache's own conditional
    /// request; otherwise the answer as it came, kept as it streams by when it may be.
    fn answered_rest(
        self: &Arc<Self>,
        key: Key,
        held: Option<Arc<Kept>>,
        asked: &HeaderMap,
        res: Response<Body>,
    ) -> Response<Body> {
        if let Some(held) = held {
            if res.status() == StatusCode::NOT_MODIFIED {
                let headers = merged(&held.headers, res.headers());
                if revalidates(&held, res.headers()) {
                    let fresh = Kept {
                        validator: held.validator.clone(),
                        headers: headers.clone(),
                        body: held.body.clone(),
                        vary: held.vary.clone(),
                        at: Instant::now(),
                    };
                    self.put_revalidated(key, fresh, held.at);
                } else {
                    // the caller still gets the kept 200 (GitHub said it has not changed), but it
                    // is kept no longer
                    self.forget(&key);
                }
                self.lock().revalidated += 1;
                return replay(held.body.clone(), headers, REVALIDATED);
            }
            // it changed (or is gone): what was kept is no longer the answer
            self.forget(&key);
        }
        if !keepable(&res, self.o.body_max) {
            return res;
        }
        let (Some(validator), Some(names)) = (validator(res.headers()), vary_names(res.headers())) else {
            return res;
        };
        let vary = names
            .into_iter()
            .map(|n| {
                let v = asked.get(&n).cloned();
                (n, v)
            })
            .collect();
        let store = self.clone();
        keep_at_end(res, self.o.body_max, move |headers, body| {
            let kept = Kept {
                headers,
                body,
                vary,
                validator: Some(validator),
                at: Instant::now(),
            };
            store.put(false, key, kept);
        })
    }

    /// GitHub's answer to a background GraphQL query sent under generation `since`, kept as it
    /// streams by when it may be.
    fn answered_graphql(
        self: &Arc<Self>,
        key: Key,
        since: u64,
        asked: &HeaderMap,
        res: Response<Body>,
        // the flight's gate: held until the answer has been kept, or found not to be
        gate: Option<OwnedMutexGuard<()>>,
    ) -> Response<Body> {
        if !keepable(&res, self.o.body_max) {
            return res;
        }
        let Some(names) = vary_names(res.headers()) else {
            return res;
        };
        let vary = names
            .into_iter()
            .map(|n| {
                let v = asked.get(&n).cloned();
                (n, v)
            })
            .collect();
        let store = self.clone();
        keep_at_end(res, self.o.body_max, move |headers, body| {
            // an answer with errors (a rate limit, a timeout, a partial result) is not given again
            let clean = serde_json::from_slice::<Value>(&body)
                .is_ok_and(|v| v.get("data").is_some_and(|d| !d.is_null()) && v.get("errors").is_none());
            if clean {
                let kept = Kept {
                    headers: unstamped(headers),
                    body,
                    vary,
                    validator: None,
                    at: Instant::now(),
                };
                store.keep_graphql(since, key, kept);
            }
            // whoever waited for this answer may look now
            drop(gate);
        })
    }
}

/// The body of a `POST …/graphql` when it is one query ([`is_query`]), parsed; none for a
/// mutation, a subscription, or a body that is not one JSON query.
pub(super) fn graphql_query(body: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(body).ok()?;
    is_query(v.get("query")?.as_str()?).then_some(v)
}

/// A request that may write, in flight: the kept GraphQL answers are dropped when it is sent and
/// again when it is done (answered, failed or dropped), so none kept meanwhile outlives it.
struct Writing(Arc<CacheStore>);

impl Writing {
    fn start(store: Arc<CacheStore>) -> Writing {
        store.wrote();
        Writing(store)
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.wrote();
    }
}

/// A body that streams on as it comes and keeps a copy, up to `max` bytes. When it has all come
/// (and was no larger), `done` gets the copy; a body that fails, is larger, or is dropped
/// unfinished gives nothing.
struct Tee {
    inner: Body,
    copy: Option<Vec<u8>>,
    max: usize,
    done: Option<Box<dyn FnOnce(Bytes) + Send>>,
}

impl Tee {
    fn finish(&mut self) {
        if let (Some(copy), Some(done)) = (self.copy.take(), self.done.take()) {
            done(Bytes::from(copy));
        }
    }
}

impl HttpBody for Tee {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    let fits = this.copy.as_ref().is_some_and(|c| c.len() + data.len() <= this.max);
                    match this.copy.as_mut() {
                        Some(c) if fits => c.extend_from_slice(data),
                        _ => this.copy = None,
                    }
                }
                // hyper stops polling once a body says it has ended, so the end is seen here too
                if this.inner.is_end_stream() {
                    this.finish();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                this.copy = None;
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                this.finish();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// `res` as it came, its body copied as it streams by; at its end `done` gets the head's headers
/// and the body, when the body was at most `max` bytes.
fn keep_at_end(
    res: Response<Body>,
    max: usize,
    done: impl FnOnce(HeaderMap, Bytes) + Send + 'static,
) -> Response<Body> {
    let (parts, body) = res.into_parts();
    let headers = parts.headers.clone();
    let mut tee = Tee {
        inner: body,
        copy: Some(Vec::new()),
        max,
        done: Some(Box::new(move |b: Bytes| done(headers, b))),
    };
    if tee.inner.is_end_stream() {
        tee.finish();
    }
    Response::from_parts(parts, tee.boxed_unsync())
}

/// `/_cake/spend` with the cache's counts added as `cache`.
async fn with_counts(res: Response<Body>, store: &CacheStore) -> Response<Body> {
    if !res.status().is_success() {
        return res;
    }
    let (parts, body) = res.into_parts();
    let bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => return Response::from_parts(parts, full(Bytes::new())),
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(mut v) if v.is_object() => {
            v["cache"] = store.counts();
            json_response(&v)
        }
        _ => Response::from_parts(parts, full(bytes)),
    }
}

/// What the cache does with one request.
enum Plan {
    /// on, untouched
    Pass,
    /// a REST GET, kept by this key
    Rest(Key),
    /// a `POST …/graphql`; a query or not is known once its body is read. `keep`: a background
    /// caller's query that may be answered from the cache and kept
    Graphql { keep: bool },
    /// any other request but a GET or HEAD: it may write
    Write,
}

/// The Cache layer: see the module. Sits between Budget and Spend.
#[derive(Debug, Clone)]
pub struct CacheLayer {
    store: Arc<CacheStore>,
    book: Arc<Book>,
    token: Token,
}

/// Whose token an answer is kept under.
#[derive(Debug, Clone, Copy)]
enum Token {
    /// the one token Forward sends every request under: its keyed hash
    Hub(u64),
    /// each request's own `Authorization`, which Forward passes on
    /// ([`super::Forward::passthrough`]): hashed per request
    Caller,
}

impl CacheLayer {
    /// Keep answers in `store`, write GraphQL answers given from it into `book`. `token` is the
    /// one Forward sends under; only a keyed hash of it is kept.
    pub fn new(store: Arc<CacheStore>, book: Arc<Book>, token: Option<&str>) -> Self {
        let token = Token::Hub(store.identity(token));
        CacheLayer { store, book, token }
    }

    /// The same, for a Forward that passes each caller's own token on: every answer is kept
    /// under a keyed hash of the `Authorization` of the request that fetched it, and given back
    /// only to a request that sends the same.
    pub fn per_caller(store: Arc<CacheStore>, book: Arc<Book>) -> Self {
        CacheLayer {
            store,
            book,
            token: Token::Caller,
        }
    }
}

impl<S> Layer<S> for CacheLayer {
    type Service = Cache<S>;

    fn layer(&self, inner: S) -> Cache<S> {
        Cache {
            inner,
            store: self.store.clone(),
            book: self.book.clone(),
            token: self.token,
        }
    }
}

/// See [`CacheLayer`].
#[derive(Debug, Clone)]
pub struct Cache<S> {
    inner: S,
    store: Arc<CacheStore>,
    book: Arc<Book>,
    token: Token,
}

impl<S> Cache<S> {
    /// The token `req` is answered under, as the cache knows it.
    fn token_of(&self, req: &Request<Body>) -> u64 {
        // a pool's read is kept under the pool's own identity, apart from every token's
        if let Some(pool) = req.extensions().get::<PoolAuth>() {
            return pool.id.0;
        }
        match self.token {
            Token::Hub(t) => t,
            Token::Caller => self.store.caller_identity(req.headers()),
        }
    }

    fn plan(&self, req: &Request<Body>) -> Plan {
        let o = self.store.o;
        if !o.on {
            return Plan::Pass;
        }
        let path = req.uri().path();
        let h = req.headers();
        // a caller that wants it fresh is neither answered from the cache nor kept; a write of its
        // still drops what is kept
        let fresh = says(h, "no-store") || says(h, "no-cache");
        let method = req.method();
        if method == Method::GET {
            if fresh {
                return Plan::Pass;
            }
            let conditional = [IF_NONE_MATCH, IF_MODIFIED_SINCE, IF_MATCH, IF_UNMODIFIED_SINCE, IF_RANGE, RANGE]
                .into_iter()
                .any(|n| h.contains_key(n));
            let uploads = path.starts_with("/uploads")
                || path.contains("/api/uploads/")
                || h
                    .get(HOST)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("uploads."));
            if conditional || uploads || path == RATE_LIMIT_PATH {
                return Plan::Pass;
            }
            let target = req
                .uri()
                .path_and_query()
                .map_or_else(|| path.to_string(), |p| p.as_str().to_string());
            return Plan::Rest(Key {
                token: self.token_of(req),
                target,
                headers: keyed(h),
                document: None,
            });
        }
        // a HEAD reads; with no GraphQL TTL there is nothing kept that a write could make stale
        if method == Method::HEAD || o.graphql_ttl.is_zero() {
            return Plan::Pass;
        }
        if method == Method::POST && path.ends_with("/graphql") {
            let background = req
                .extensions()
                .get::<Caller>()
                .is_some_and(|c| c.kind == Kind::Background);
            return Plan::Graphql {
                keep: background && !fresh,
            };
        }
        Plan::Write
    }

    /// A read the Budget would refuse at the reserve ([`AtReserve`]): a background caller's kept
    /// copy, given stale; else [`NoStale`]. Never sent on, whatever the plan.
    fn at_reserve(&self, req: Request<Body>) -> BoxFuture<Result<Response<Body>, Infallible>> {
        let store = self.store.clone();
        let book = self.book.clone();
        let background = req
            .extensions()
            .get::<Caller>()
            .is_some_and(|c| c.kind == Kind::Background);
        match self.plan(&req) {
            Plan::Rest(key) if background => {
                let res = match store.stale(false, &key, req.headers(), Instant::now()) {
                    Some(kept) => stale_answer(&book, Asker::of(&req), None, &kept, RESERVE, None),
                    None => no_stale(),
                };
                Box::pin(async move { Ok::<Response<Body>, Infallible>(res) })
            }
            Plan::Graphql { keep: true } => {
                let token = self.token_of(&req);
                Box::pin(async move {
                    let (mut req, body) = match peek_graphql(req).await {
                        Ok(peeked) => peeked,
                        Err(_) => return Ok(no_stale()),
                    };
                    let Some(query) = body.as_deref().and_then(graphql_query) else {
                        return Ok(no_stale());
                    };
                    // as the query was kept: asked plain
                    req.headers_mut().remove(ACCEPT_ENCODING);
                    let key = store.graphql_key(token, &req, &query);
                    Ok::<Response<Body>, Infallible>(match store.stale(true, &key, req.headers(), Instant::now()) {
                        Some(kept) => {
                            let op = body.as_deref().and_then(graphql_operation);
                            stale_answer(&book, Asker::of(&req), op, &kept, RESERVE, None)
                        }
                        None => no_stale(),
                    })
                })
            }
            _ => Box::pin(async { Ok::<Response<Body>, Infallible>(no_stale()) }),
        }
    }
}

/// The inner service's call, boxed: what the Cache's futures hold in place of `S::Future`.
type Sender = Box<dyn FnOnce(Request<Body>) -> BoxFuture<Result<Response<Body>, Infallible>> + Send>;

impl<S> Service<Request<Body>> for Cache<S>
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
        // the inner call is boxed out here, so no async block below holds `S` or `S::Future` (a
        // generic future awaited in a boxed `async move` trips rustc's "`Send` is not general
        // enough", rust-lang/rust#102211), as in Budget and Spend
        let send: Sender = Box::new(move |req: Request<Body>| -> BoxFuture<Result<Response<Body>, Infallible>> {
            Box::pin(inner.call(req))
        });
        let store = self.store.clone();
        if store.o.on && req.uri().path() == SPEND_PATH {
            let sent = send(req);
            return Box::pin(async move {
                match sent.await {
                    Ok(res) => Ok(with_counts(res, &store).await),
                    Err(e) => Err(e),
                }
            });
        }
        // first, whatever the plan: a read the Budget would refuse is never sent on
        if req.extensions().get::<AtReserve>().is_some() {
            return self.at_reserve(req);
        }
        match self.plan(&req) {
            Plan::Pass => send(req),
            Plan::Rest(key) => {
                let held = store.lookup(false, &key, req.headers(), Instant::now());
                let asked = req.headers().clone();
                // a background read GitHub refuses with a rate limit may be given its copy stale
                let asker = req
                    .extensions()
                    .get::<Caller>()
                    .is_some_and(|c| c.kind == Kind::Background)
                    .then(|| Asker::of(&req));
                let book = self.book.clone();
                if let Some(held) = &held {
                    if let Some((name, value)) = &held.validator {
                        req.headers_mut().insert(name.clone(), value.clone());
                        req.extensions_mut().insert(Revalidating);
                    }
                }
                let sent = send(req);
                Box::pin(async move {
                    match sent.await {
                        Ok(res) => {
                            if let Some(asker) = asker.filter(|_| rate_limited(&res)) {
                                if let Some(kept) = store.stale(false, &key, &asked, Instant::now()) {
                                    let over = Some(res.headers());
                                    return Ok(stale_answer(&book, asker, None, &kept, RATE_LIMITED, over));
                                }
                            }
                            Ok(store.answered_rest(key, held, &asked, res))
                        }
                        Err(e) => Err(e),
                    }
                })
            }
            Plan::Write => {
                let writing = Writing::start(store);
                let sent = send(req);
                Box::pin(async move {
                    let res = sent.await;
                    drop(writing);
                    res
                })
            }
            Plan::Graphql { keep } => {
                let book = self.book.clone();
                let token = self.token_of(&req);
                Box::pin(async move {
                    let (mut req, body) = match peek_graphql(req).await {
                        Ok(peeked) => peeked,
                        Err(bad) => return Ok(bad),
                    };
                    let Some(query) = body.as_deref().and_then(graphql_query) else {
                        // a mutation, or a body not read whole: it may write
                        let writing = Writing::start(store.clone());
                        let sent = send(req);
                        let res = sent.await;
                        drop(writing);
                        return res;
                    };
                    if !keep {
                        let sent = send(req);
                        return sent.await;
                    }
                    // asked plain, so the answer can be read for errors and kept; the caller (gh's
                    // Go transport asks for gzip by itself) takes it uncompressed
                    req.headers_mut().remove(ACCEPT_ENCODING);
                    let key = store.graphql_key(token, &req, &query);
                    // look; on a miss lead the flight, or follow the one in the air and look again
                    // once its answer is in (a miss then is sent, with no gate)
                    let mut gate = None;
                    let mut waited = false;
                    loop {
                        let Some(kept) = store.lookup(true, &key, req.headers(), Instant::now()) else {
                            if waited {
                                break;
                            }
                            match store.board(&key) {
                                Flight::Lead(g) => {
                                    gate = Some(g);
                                    break;
                                }
                                Flight::Follow(g) => {
                                    drop(g.lock().await);
                                    waited = true;
                                    continue;
                                }
                            }
                        };
                        if waited {
                            store.followed();
                        }
                        let caller = req.extensions().get::<Caller>().cloned().unwrap_or_else(|| Caller {
                            label: "unknown".into(),
                            ..Caller::default()
                        });
                        book.record(Entry {
                            ts: now(),
                            caller,
                            method: req.method().to_string(),
                            path: req.uri().path().to_string(),
                            op: body.as_deref().and_then(graphql_operation),
                            status: StatusCode::OK.as_u16(),
                            from: BY_HUB,
                            rate: Rate::default(),
                            ms: 0,
                            refused: None,
                            cache: Some(TTL_HIT.to_string()),
                            token: req.extensions().get::<TokenId>().copied(),
                        });
                        let mut res = replay(kept.body.clone(), kept.headers.clone(), TTL_HIT);
                        res.headers_mut().insert(AGE, HeaderValue::from(kept.at.elapsed().as_secs()));
                        return Ok(res);
                    }
                    let asked = req.headers().clone();
                    let asker = Asker::of(&req);
                    // read before it is sent: a write that starts or ends after this keeps the
                    // answer out
                    let since = store.generation();
                    let sent = send(req);
                    match sent.await {
                        // GitHub's rate limit: the last good answer, stale, when there is one
                        Ok(res) if rate_limited(&res) => match store.stale(true, &key, &asked, Instant::now()) {
                            Some(kept) => {
                                drop(gate);
                                let op = body.as_deref().and_then(graphql_operation);
                                let over = Some(res.headers());
                                Ok(stale_answer(&book, asker, op, &kept, RATE_LIMITED, over))
                            }
                            None => Ok(store.answered_graphql(key, since, &asked, res, gate)),
                        },
                        // GitHub's rate limit said inside a 200 (`errors[].type` RATE_LIMITED): read
                        // ahead only when there is a copy to give in its place
                        Ok(res) if res.status() == StatusCode::OK => {
                            let Some(kept) = store.stale(true, &key, &asked, Instant::now()) else {
                                return Ok(store.answered_graphql(key, since, &asked, res, gate));
                            };
                            let (res, read) = read_ahead(res, store.o.body_max).await;
                            if read.as_deref().is_some_and(graphql_rate_limited) {
                                drop(gate);
                                let op = body.as_deref().and_then(graphql_operation);
                                let over = Some(res.headers());
                                return Ok(stale_answer(&book, asker, op, &kept, RATE_LIMITED, over));
                            }
                            Ok(store.answered_graphql(key, since, &asked, res, gate))
                        }
                        Ok(res) => Ok(store.answered_graphql(key, since, &asked, res, gate)),
                        Err(e) => Err(e),
                    }
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    #[test]
    fn a_graphql_rate_limit_is_read_by_type_or_by_message() {
        assert!(graphql_rate_limited(br#"{"data":null,"errors":[{"type":"RATE_LIMITED"}]}"#));
        let said = br#"{"errors":[{"message":"API rate limit already exceeded for user ID 1."}]}"#;
        assert!(graphql_rate_limited(said));
        assert!(!graphql_rate_limited(br#"{"data":null,"errors":[{"type":"NOT_FOUND","message":"no"}]}"#));
        assert!(!graphql_rate_limited(br#"{"data":{"viewer":{"login":"rate limit already exceeded"}}}"#));
        assert!(!graphql_rate_limited(b"not json"));
    }

    type Seen = Arc<Mutex<Vec<(Method, String, HeaderMap)>>>;
    type Answer = Arc<dyn Fn(&Method, &HeaderMap, usize) -> Response<Body> + Send + Sync>;

    /// A fake upstream: keeps each request's method, path and headers, and answers with
    /// `answer(method, headers, n)`, `n` counting the requests from 1.
    #[derive(Clone)]
    struct Fake {
        seen: Seen,
        answer: Answer,
    }

    impl Fake {
        fn new(answer: impl Fn(&Method, &HeaderMap, usize) -> Response<Body> + Send + Sync + 'static) -> Fake {
            Fake {
                seen: Seen::default(),
                answer: Arc::new(answer),
            }
        }

        fn sent(&self) -> usize {
            self.seen.lock().unwrap().len()
        }

        /// The `If-None-Match` of the `i`th request (from 0).
        fn if_none_match(&self, i: usize) -> Option<String> {
            let seen = self.seen.lock().unwrap();
            seen[i].2.get(IF_NONE_MATCH).map(|v| v.to_str().unwrap().to_string())
        }
    }

    impl Service<Request<Body>> for Fake {
        type Response = Response<Body>;
        type Error = Infallible;
        type Future = BoxFuture<Result<Response<Body>, Infallible>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: Request<Body>) -> Self::Future {
            let (parts, _body) = req.into_parts();
            let n = {
                let mut seen = self.seen.lock().unwrap();
                seen.push((parts.method.clone(), parts.uri.to_string(), parts.headers.clone()));
                seen.len()
            };
            let res = (self.answer)(&parts.method, &parts.headers, n);
            Box::pin(async move { Ok(res) })
        }
    }

    /// An answer with this status, these headers and this body, and GitHub's rate-limit
    /// remaining set to `remaining`.
    fn answer(status: StatusCode, headers: &[(&str, &str)], body: String, remaining: usize) -> Response<Body> {
        let mut r = Response::new(full(body));
        *r.status_mut() = status;
        for (k, v) in headers {
            r.headers_mut()
                .append(HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
        }
        r.headers_mut()
            .insert("x-ratelimit-remaining", HeaderValue::from(5000 - remaining));
        r
    }

    /// GitHub, roughly: a 304 to `If-None-Match: "v1"`, else a 200 with ETag `"v1"` whose body
    /// says which request it answered.
    fn github() -> Fake {
        Fake::new(|_, h, n| {
            if h.get(IF_NONE_MATCH).is_some_and(|v| v == "\"v1\"") {
                answer(StatusCode::NOT_MODIFIED, &[("etag", "\"v1\"")], String::new(), n)
            } else {
                answer(StatusCode::OK, &[("etag", "\"v1\"")], format!("answer {n}"), n)
            }
        })
    }

    fn layer(store: &Arc<CacheStore>, token: &str) -> CacheLayer {
        CacheLayer::new(store.clone(), Arc::new(Book::default()), Some(token))
    }

    fn store(o: CacheOptions) -> Arc<CacheStore> {
        Arc::new(CacheStore::new(o))
    }

    /// Send one request through `svc` as a caller of `kind`; the answer, its body not yet read.
    async fn request<S>(
        svc: &mut S,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
        kind: Kind,
    ) -> Response<Body>
    where
        S: Service<Request<Body>, Response = Response<Body>, Error = Infallible>,
    {
        let mut b = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b.header(CONTENT_LENGTH, body.len()).body(full(body.to_string())).unwrap();
        req.extensions_mut().insert(Caller {
            label: "test".into(),
            kind,
            ..Caller::default()
        });
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
        svc.call(req).await.unwrap()
    }

    /// [`request`], read whole: the status, headers and body.
    async fn send<S>(
        svc: &mut S,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
        kind: Kind,
    ) -> (StatusCode, HeaderMap, String)
    where
        S: Service<Request<Body>, Response = Response<Body>, Error = Infallible>,
    {
        let res = request(svc, method, path, headers, body, kind).await;
        let (parts, body) = res.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (parts.status, parts.headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    const BG: Kind = Kind::Background;

    #[tokio::test]
    async fn a_repeat_get_sends_if_none_match_and_a_304_replays_the_kept_200() {
        let up = github();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        let (status, h, body) = send(&mut svc, Method::GET, "/repos/o/r/pulls/7?per_page=100", &[], "", BG).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "answer 1"));
        assert!(h.get(CACHE_HEADER).is_none());
        assert_eq!(up.if_none_match(0), None);

        let (status, h, body) = send(&mut svc, Method::GET, "/repos/o/r/pulls/7?per_page=100", &[], "", BG).await;
        assert_eq!(up.if_none_match(1).as_deref(), Some("\"v1\""));
        assert_eq!(status, StatusCode::OK, "the 304 is given back as the kept 200");
        assert_eq!(body, "answer 1");
        assert_eq!(h[CACHE_HEADER], REVALIDATED);
        assert_eq!(h["x-ratelimit-remaining"], "4998", "the 304's fresh rate limit, not the 200's");
        assert_eq!(h[ETAG], "\"v1\"");

        // another query string is another answer
        let (_, _, body) = send(&mut svc, Method::GET, "/repos/o/r/pulls/7?per_page=50", &[], "", BG).await;
        assert_eq!(body, "answer 3");
        assert_eq!(up.if_none_match(2), None);
        // and another Accept
        let accept = [("accept", "application/vnd.github.raw+json")];
        send(&mut svc, Method::GET, "/repos/o/r/pulls/7?per_page=100", &accept, "", BG).await;
        assert_eq!(up.if_none_match(3), None);
        assert_eq!(svc.store.counts()["rest"]["revalidated"], 1);
    }

    #[tokio::test]
    async fn a_different_token_does_not_get_another_tokens_kept_answer() {
        let shared = store(CacheOptions::default());
        let up = github();
        let mut a = layer(&shared, "token-a").layer(up.clone());
        let mut b = layer(&shared, "token-b").layer(up.clone());
        assert_eq!(send(&mut a, Method::GET, "/user", &[], "", BG).await.2, "answer 1");
        let (_, h, body) = send(&mut b, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(up.if_none_match(1), None, "token b has nothing kept");
        assert_eq!(body, "answer 2");
        assert!(h.get(CACHE_HEADER).is_none());
        // each token revalidates its own
        assert_eq!(send(&mut a, Method::GET, "/user", &[], "", BG).await.2, "answer 1");
        assert_eq!(send(&mut b, Method::GET, "/user", &[], "", BG).await.2, "answer 2");
        assert_eq!(shared.counts()["rest"]["kept"], 2);
        let shown = format!("{shared:?} {:?}", layer(&shared, "token-a"));
        assert!(!shown.contains("token-a") && !shown.contains("token-b"), "{shown}");
    }

    #[tokio::test]
    async fn a_callers_own_if_none_match_passes_through_untouched() {
        let up = github();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        let (status, h, body) = send(&mut svc, Method::GET, "/user", &[("if-none-match", "\"v0\"")], "", BG).await;
        assert_eq!(up.if_none_match(1).as_deref(), Some("\"v0\""), "the caller's, not the kept one's");
        assert_eq!((status, body.as_str()), (StatusCode::OK, "answer 2"));
        assert!(h.get(CACHE_HEADER).is_none());
        let (status, h, body) = send(&mut svc, Method::GET, "/user", &[("if-none-match", "\"v1\"")], "", BG).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "the caller's own 304 comes back as a 304");
        assert_eq!(body, "");
        assert!(h.get(CACHE_HEADER).is_none());
        assert_eq!(up.sent(), 3);
    }

    #[tokio::test]
    async fn a_post_is_never_kept() {
        let up = github();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        for _ in 0..2 {
            send(&mut svc, Method::POST, "/repos/o/r/issues", &[], r#"{"title":"x"}"#, BG).await;
        }
        assert_eq!(up.sent(), 2);
        assert_eq!(up.if_none_match(1), None);
        // nor a PATCH
        send(&mut svc, Method::PATCH, "/repos/o/r/issues/1", &[], "{}", BG).await;
        send(&mut svc, Method::PATCH, "/repos/o/r/issues/1", &[], "{}", BG).await;
        assert_eq!(up.if_none_match(3), None);
        assert_eq!(svc.store.counts()["rest"]["kept"], 0);
    }

    #[tokio::test]
    async fn answers_that_must_not_be_kept_are_not() {
        for (why, headers, status) in [
            ("no-store", vec![("cache-control", "private, no-store")], StatusCode::OK),
            ("a cookie", vec![("set-cookie", "s=1")], StatusCode::OK),
            ("vary *", vec![("vary", "*")], StatusCode::OK),
            ("not a 200", vec![], StatusCode::NON_AUTHORITATIVE_INFORMATION),
        ] {
            let up = Fake::new(move |_, _, n| {
                let mut hs = headers.clone();
                hs.push(("etag", "\"v1\""));
                answer(status, &hs, format!("answer {n}"), n)
            });
            let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
            send(&mut svc, Method::GET, "/user", &[], "", BG).await;
            send(&mut svc, Method::GET, "/user", &[], "", BG).await;
            assert_eq!(up.if_none_match(1), None, "{why}");
            assert_eq!(svc.store.counts()["rest"]["kept"], 0, "{why}");
        }
        // no validator: nothing to revalidate with
        let up = Fake::new(|_, _, n| answer(StatusCode::OK, &[], format!("answer {n}"), n));
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(svc.store.counts()["rest"]["kept"], 0);
        // private is kept: it is kept per token
        let up = Fake::new(|_, h, n| {
            if h.contains_key(IF_NONE_MATCH) {
                answer(StatusCode::NOT_MODIFIED, &[], String::new(), n)
            } else {
                answer(StatusCode::OK, &[("etag", "\"v1\""), ("cache-control", "private, max-age=60")], "x".into(), n)
            }
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(send(&mut svc, Method::GET, "/user", &[], "", BG).await.2, "x");
        assert!(up.if_none_match(1).is_some());
        // rate_limit and uploads go on untouched
        let up = github();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        for path in ["/rate_limit", "/rate_limit", "/uploads/x", "/uploads/x"] {
            send(&mut svc, Method::GET, path, &[], "", BG).await;
        }
        assert_eq!((up.if_none_match(1), up.if_none_match(3)), (None, None));
    }

    #[tokio::test]
    async fn a_304_that_must_not_be_kept_still_answers_but_drops_what_was_kept() {
        for (why, headers) in [
            ("no-store", vec![("etag", "\"v1\""), ("cache-control", "no-store")]),
            ("a cookie", vec![("etag", "\"v1\""), ("set-cookie", "s=1")]),
            ("another etag", vec![("etag", "\"v9\"")]),
            ("another vary", vec![("etag", "\"v1\""), ("vary", "X-Team")]),
        ] {
            let up = Fake::new(move |_, h, n| {
                if h.contains_key(IF_NONE_MATCH) {
                    answer(StatusCode::NOT_MODIFIED, &headers, String::new(), n)
                } else {
                    answer(StatusCode::OK, &[("etag", "\"v1\"")], format!("answer {n}"), n)
                }
            });
            let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
            send(&mut svc, Method::GET, "/user", &[], "", BG).await;
            let (status, h, body) = send(&mut svc, Method::GET, "/user", &[], "", BG).await;
            assert_eq!(up.if_none_match(1).as_deref(), Some("\"v1\""), "{why}");
            assert_eq!((status, body.as_str()), (StatusCode::OK, "answer 1"), "{why}");
            assert_eq!(h[CACHE_HEADER], REVALIDATED, "{why}");
            send(&mut svc, Method::GET, "/user", &[], "", BG).await;
            assert_eq!(up.if_none_match(2), None, "{why}: nothing kept to revalidate");
        }

        // a weak ETag that matches is the same, and a 304 without one keeps the kept one
        for headers in [vec![("etag", "W/\"v1\"")], vec![]] {
            let up = Fake::new(move |_, h, n| {
                if h.contains_key(IF_NONE_MATCH) {
                    answer(StatusCode::NOT_MODIFIED, &headers, String::new(), n)
                } else {
                    answer(StatusCode::OK, &[("etag", "\"v1\"")], format!("answer {n}"), n)
                }
            });
            let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
            for _ in 0..3 {
                send(&mut svc, Method::GET, "/user", &[], "", BG).await;
            }
            assert_eq!(up.if_none_match(2).as_deref(), Some("\"v1\""));
        }
    }

    #[tokio::test]
    async fn a_200_to_the_caches_own_request_replaces_what_was_kept() {
        // "v1" for the first two requests, "v2" from the third on
        let up = Fake::new(|_, h, n| {
            let etag = if n < 3 { "\"v1\"" } else { "\"v2\"" };
            if h.get(IF_NONE_MATCH).is_some_and(|v| v == etag) {
                answer(StatusCode::NOT_MODIFIED, &[("etag", etag)], String::new(), n)
            } else {
                answer(StatusCode::OK, &[("etag", etag)], format!("answer {n}"), n)
            }
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(send(&mut svc, Method::GET, "/user", &[], "", BG).await.2, "answer 1");
        // it changed: GitHub's 200 goes to the caller as it came, and is kept in place of v1
        let (status, h, body) = send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(up.if_none_match(2).as_deref(), Some("\"v1\""));
        assert_eq!((status, body.as_str()), (StatusCode::OK, "answer 3"));
        assert!(h.get(CACHE_HEADER).is_none());
        let (_, h, body) = send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(up.if_none_match(3).as_deref(), Some("\"v2\""));
        assert_eq!(body, "answer 3");
        assert_eq!(h[CACHE_HEADER], REVALIDATED);
        assert_eq!(svc.store.counts()["rest"]["kept"], 1);
    }

    #[tokio::test]
    async fn an_answer_is_given_back_only_to_a_request_that_matches_its_vary() {
        let up = Fake::new(|_, h, n| {
            if h.get(IF_NONE_MATCH).is_some_and(|v| v == "\"v1\"") {
                answer(StatusCode::NOT_MODIFIED, &[("etag", "\"v1\"")], String::new(), n)
            } else {
                answer(StatusCode::OK, &[("etag", "\"v1\""), ("vary", "X-Team")], format!("answer {n}"), n)
            }
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        let (a, b) = ([("x-team", "a")], [("x-team", "b")]);
        assert_eq!(send(&mut svc, Method::GET, "/user", &a, "", BG).await.2, "answer 1");
        // another X-Team: not revalidated against a's answer
        let (_, h, body) = send(&mut svc, Method::GET, "/user", &b, "", BG).await;
        assert_eq!(up.if_none_match(1), None);
        assert_eq!(body, "answer 2");
        assert!(h.get(CACHE_HEADER).is_none());
        // b's answer is kept in its place
        assert_eq!(send(&mut svc, Method::GET, "/user", &b, "", BG).await.2, "answer 2");
        assert_eq!(up.if_none_match(2).as_deref(), Some("\"v1\""));
        send(&mut svc, Method::GET, "/user", &a, "", BG).await;
        assert_eq!(up.if_none_match(3), None);
    }

    /// A body that comes in these frames, one at a time: text, or an error.
    struct Frames(std::collections::VecDeque<Result<Bytes, BoxError>>);

    impl HttpBody for Frames {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
            Poll::Ready(self.0.pop_front().map(|f| f.map(Frame::data)))
        }
    }

    fn frames(parts: &[Result<&'static str, &'static str>]) -> Body {
        let parts = parts
            .iter()
            .map(|p| match p {
                Ok(text) => Ok(Bytes::from(text.to_string())),
                Err(why) => Err(BoxError::from(*why)),
            })
            .collect();
        Frames(parts).boxed_unsync()
    }

    #[tokio::test]
    async fn a_body_in_many_frames_is_kept_whole_and_one_that_fails_partway_is_not() {
        let up = Fake::new(|_, h, n| {
            if h.get(IF_NONE_MATCH).is_some_and(|v| v == "\"v1\"") {
                return answer(StatusCode::NOT_MODIFIED, &[("etag", "\"v1\"")], String::new(), n);
            }
            let mut r = answer(StatusCode::OK, &[("etag", "\"v1\"")], String::new(), n);
            *r.body_mut() = frames(&[Ok("ans"), Ok("wer "), Ok("1")]);
            r
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        assert_eq!(send(&mut svc, Method::GET, "/user", &[], "", BG).await.2, "answer 1");
        let (_, h, body) = send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(up.if_none_match(1).as_deref(), Some("\"v1\""));
        assert_eq!(body, "answer 1", "kept whole");
        assert_eq!(h[CACHE_HEADER], REVALIDATED);

        let up = Fake::new(|_, _, n| {
            let mut r = answer(StatusCode::OK, &[("etag", "\"v1\"")], String::new(), n);
            *r.body_mut() = frames(&[Ok("ans"), Err("the connection was reset")]);
            r
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        let res = request(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert!(res.into_body().collect().await.is_err(), "the caller sees the error");
        assert_eq!(svc.store.counts()["rest"]["kept"], 0);
        let _ = request(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(up.if_none_match(1), None, "nothing kept to revalidate");
    }

    #[test]
    fn a_late_304_does_not_overwrite_a_newer_answer() {
        let s = Arc::new(CacheStore::new(CacheOptions::default()));
        let key = Key {
            token: 1,
            target: "/user".into(),
            headers: vec![],
            document: None,
        };
        let t0 = Instant::now();
        let kept = |body: &'static str, etag: &'static str, at: Instant| Kept {
            headers: HeaderMap::new(),
            body: Bytes::from_static(body.as_bytes()),
            vary: vec![],
            validator: Some((IF_NONE_MATCH, HeaderValue::from_static(etag))),
            at,
        };
        let none = HeaderMap::new();
        s.put(false, key.clone(), kept("v1", "\"v1\"", t0));
        // request A revalidates v1 ...
        let held = s.lookup(false, &key, &none, t0).unwrap();
        // ... while request B's 200 keeps v2
        s.put(false, key.clone(), kept("v2", "\"v2\"", t0 + Duration::from_secs(1)));
        // then A's 304 arrives: A's caller gets v1, and v2 stays kept
        let mut late = Response::new(full(Bytes::new()));
        *late.status_mut() = StatusCode::NOT_MODIFIED;
        late.headers_mut().insert(ETAG, HeaderValue::from_static("\"v1\""));
        let res = s.answered_rest(key.clone(), Some(held), &none, late);
        assert_eq!(res.headers()[CACHE_HEADER], REVALIDATED);
        assert_eq!(&s.lookup(false, &key, &none, t0).unwrap().body[..], b"v2");
    }

    #[tokio::test]
    async fn the_size_caps_hold() {
        let o = CacheOptions {
            entries: 2,
            body_max: 16,
            ..CacheOptions::default()
        };
        let up = Fake::new(|_, h, n| {
            if h.get(IF_NONE_MATCH).is_some_and(|v| v == "\"v1\"") {
                answer(StatusCode::NOT_MODIFIED, &[], String::new(), n)
            } else {
                answer(StatusCode::OK, &[("etag", "\"v1\"")], format!("answer {n}"), n)
            }
        });
        let mut svc = layer(&store(o), "t").layer(up.clone());
        for path in ["/a", "/b", "/c"] {
            send(&mut svc, Method::GET, path, &[], "", BG).await;
        }
        assert_eq!(svc.store.counts()["rest"]["kept"], 2, "at most two");
        // /a was the least recently used, so it went
        send(&mut svc, Method::GET, "/a", &[], "", BG).await;
        assert_eq!(up.if_none_match(3), None);
        // /c was kept (and /b went for /a)
        send(&mut svc, Method::GET, "/c", &[], "", BG).await;
        assert_eq!(up.if_none_match(4).as_deref(), Some("\"v1\""));
        send(&mut svc, Method::GET, "/b", &[], "", BG).await;
        assert_eq!(up.if_none_match(5), None);

        // a body over the cap is given whole and not kept, whether its length was declared or not
        let big = "x".repeat(17);
        let body = big.clone();
        let up = Fake::new(move |_, _, n| answer(StatusCode::OK, &[("etag", "\"v1\"")], body.clone(), n));
        let mut svc = layer(&store(o), "t").layer(up.clone());
        assert_eq!(send(&mut svc, Method::GET, "/big", &[], "", BG).await.2, big);
        send(&mut svc, Method::GET, "/big", &[], "", BG).await;
        assert_eq!(up.if_none_match(1), None);
        let declared = Fake::new(|_, _, n| answer(StatusCode::OK, &[("etag", "\"v1\""), ("content-length", "17")], "x".repeat(17), n));
        let mut svc = layer(&store(o), "t").layer(declared.clone());
        send(&mut svc, Method::GET, "/big", &[], "", BG).await;
        send(&mut svc, Method::GET, "/big", &[], "", BG).await;
        assert_eq!(declared.if_none_match(1), None);
        assert_eq!(svc.store.counts()["rest"]["kept"], 0);
    }

    #[test]
    fn the_byte_cap_drops_the_oldest_and_refuses_what_never_fits() {
        let mut l: Lru<&str, u8> = Lru::new(10, 100);
        assert!(l.put("a", 1, 60));
        assert!(l.put("b", 2, 30));
        assert!(l.put("c", 3, 30), "a goes to make room");
        assert_eq!((l.get(&"a"), l.get(&"b"), l.get(&"c")), (None, Some(2), Some(3)));
        assert_eq!(l.bytes, 60);
        assert!(!l.put("d", 4, 101));
        assert_eq!(l.len(), 2);
    }

    /// GitHub's GraphQL, roughly: a JSON answer that says which request it answered, compressed
    /// when the request accepts gzip (here a stand-in that is not JSON, marked
    /// `Content-Encoding: gzip`; tests/hub.rs sends real gzip).
    fn graphql() -> Fake {
        Fake::new(|_, h, n| {
            let body = format!(r#"{{"data":{{"viewer":{{"login":"octocat","n":{n}}}}}}}"#);
            let gzip = h
                .get(ACCEPT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"));
            if gzip {
                let headers = [("content-type", "application/json"), ("content-encoding", "gzip")];
                return answer(StatusCode::OK, &headers, format!("\u{1f}gzip {body}"), n);
            }
            let headers = [("content-type", "application/json"), ("date", "Thu, 10 Dec 2026 12:00:00 GMT")];
            answer(StatusCode::OK, &headers, body, n)
        })
    }

    const QUERY: &str = r#"{"query":"query Viewer { viewer { login } }","variables":{"a":1}}"#;

    #[tokio::test]
    async fn a_background_graphql_query_is_answered_from_the_cache_within_the_ttl() {
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        let (_, _, first) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        let (status, h, again) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 1);
        assert_eq!((status, again.as_str()), (StatusCode::OK, first.as_str()));
        assert_eq!(h[CACHE_HEADER], TTL_HIT);
        // with nothing true only of the moment GitHub answered, and how old it is
        assert!(h.get("x-ratelimit-remaining").is_none() && h.get("date").is_none(), "{h:?}");
        assert_eq!(h[AGE], "0");
        assert_eq!(h["content-type"], "application/json");
        // other variables are another query
        let other = r#"{"query":"query Viewer { viewer { login } }","variables":{"a":2}}"#;
        send(&mut svc, Method::POST, "/graphql", &[], other, BG).await;
        assert_eq!(up.sent(), 2);
        // and the hit was written into the book, marked
        let t = svc.book.totals(now());
        assert_eq!(t["cached"], 1, "{t}");
        assert_eq!(t["calls"], 0, "the book had only the hit: {t}");
        assert_eq!(svc.store.counts()["graphql"]["hits"], 1);

        // with the GraphQL TTL off, every query goes
        let up = graphql();
        let o = CacheOptions {
            graphql_ttl: Duration::ZERO,
            ..CacheOptions::default()
        };
        let mut svc = layer(&store(o), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 2);
    }

    #[test]
    fn a_kept_graphql_answer_is_given_until_its_ttl() {
        let s = CacheStore::new(CacheOptions::default());
        let key = Key {
            token: 1,
            target: "/graphql".into(),
            headers: vec![],
            document: Some(7),
        };
        let at = Instant::now();
        let kept = Kept {
            headers: HeaderMap::new(),
            body: Bytes::from_static(b"{}"),
            vary: vec![],
            validator: None,
            at,
        };
        s.put(true, key.clone(), kept);
        let none = HeaderMap::new();
        assert!(s.lookup(true, &key, &none, at + GRAPHQL_TTL - Duration::from_millis(1)).is_some());
        assert!(s.lookup(true, &key, &none, at + GRAPHQL_TTL).is_none());
        let stale = s.stale(true, &key, &none, at + GRAPHQL_TTL);
        assert!(stale.is_some(), "past its TTL it is kept for serve-stale");
    }

    #[tokio::test]
    async fn a_graphql_mutation_is_never_kept() {
        assert!(is_query("query Viewer { viewer { login } }"));
        assert!(is_query("{ viewer { login } }"));
        assert!(!is_query("mutation M { addStar(input: {starrableId: \"x\"}) { clientMutationId } }"));
        assert!(!is_query("query Q { a }\nmutation M { b }"));
        assert!(!is_query("subscription S { a }"));
        // a field, a type or a comment that only says the word is still a query
        assert!(is_query("query R { repository(owner: \"o\", name: \"r\") { viewerSubscription } }"));
        assert!(is_query("{ __schema { mutationType { name } subscriptionType { name } } }"));
        assert!(is_query("# no mutation here\nquery Q { a(s: \"mutation M { b }\") }"));
        assert!(is_query("fragment F on PullRequest { id }\nquery Q { node(id: \"x\") { ...F } }"));
        assert!(!is_query("  mutation{ b }"));
        assert!(!is_query("query Q { a }\n\nsubscription S { b }"));
        // what cannot be read through is not a query
        assert!(!is_query("query Q { a(s: \"open) }"));
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        let m = r#"{"query":"mutation M { addStar(input: {starrableId: \"x\"}) { clientMutationId } }"}"#;
        for _ in 0..2 {
            let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &[], m, BG).await;
            assert!(h.get(CACHE_HEADER).is_none());
        }
        assert_eq!(up.sent(), 2);
        assert_eq!(svc.store.counts()["graphql"]["kept"], 0);
    }

    #[test]
    fn a_query_is_keyed_without_its_spacing_commas_or_comments() {
        let one = normalize("query Q($n: Int = 1, $o: String) {\n  a(n: $n) {  b # why\n c }\n}").unwrap();
        let two = normalize("query Q($n:Int=1 $o:String){a(n:$n){b c}}").unwrap();
        assert_eq!(one, two);
        assert_eq!(two, "query Q($n:Int=1$o:String){a(n:$n){b c}}");
        // inside a string every byte stays
        let s = normalize("{ a(s: \"x,  # y\") }").unwrap();
        assert_eq!(s, "{a(s:\"x,  # y\")}");
        assert_ne!(normalize("{ a(s: \"x y\") }"), normalize("{ a(s: \"x  y\") }"));
        assert_eq!(normalize("{ a(s: \"open) }"), None);
    }

    const MUTATION: &str = r#"{"query":"mutation M { addComment(input: {subjectId: \"x\", body: \"y\"}) { clientMutationId } }"}"#;

    #[tokio::test]
    async fn after_a_write_the_same_query_goes_to_github() {
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 1, "the second was answered from the cache");

        // a mutation, even a key run's, within the TTL
        send(&mut svc, Method::POST, "/graphql", &[], MUTATION, Kind::KeyRun).await;
        let (_, h, body) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 3, "the query after the mutation went to GitHub");
        assert!(h.get(CACHE_HEADER).is_none());
        assert!(body.contains(r#""n":3"#), "{body}");

        // a REST write does the same
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 3, "kept again");
        send(&mut svc, Method::POST, "/repos/o/r/issues/7/comments", &[], r#"{"body":"x"}"#, BG).await;
        let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 5, "the query after the REST POST went to GitHub");
        assert!(h.get(CACHE_HEADER).is_none());

        // whatever the write's answer
        let up = Fake::new(|_, _, n| {
            if n == 2 {
                return answer(StatusCode::BAD_GATEWAY, &[], "down".into(), n);
            }
            let body = format!(r#"{{"data":{{"viewer":{{"n":{n}}}}}}}"#);
            answer(StatusCode::OK, &[], body, n)
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        let (status, _, _) = send(&mut svc, Method::POST, "/graphql", &[], MUTATION, BG).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 3);
    }

    #[tokio::test]
    async fn a_query_answered_across_a_write_is_not_kept() {
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        // the query is answered, its body still on its way, when a write goes through
        let res = request(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        send(&mut svc, Method::PATCH, "/repos/o/r/pulls/7", &[], "{}", BG).await;
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert!(body.starts_with(br#"{"data""#), "{body:?}");
        assert_eq!(svc.store.counts()["graphql"]["kept"], 0, "sent before the write, so not kept");
        let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert!(h.get(CACHE_HEADER).is_none());
        assert_eq!(up.sent(), 3);
    }

    #[tokio::test]
    async fn a_query_with_other_id_format_or_schema_features_is_another_query() {
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        let switches = [
            ("x-github-next-global-id", "1"),
            ("graphql-features", "merge_queue"),
            ("time-zone", "Europe/Paris"),
        ];
        for (i, switch) in switches.into_iter().enumerate() {
            let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &[switch], QUERY, BG).await;
            assert!(h.get(CACHE_HEADER).is_none(), "{switch:?}");
            assert_eq!(up.sent(), i + 2, "{switch:?}");
        }
        // who calls, and with what agent, does not matter
        let headers = [
            ("user-agent", "GitHub CLI 2.98.0"),
            (CALLER_HEADER, "fleet-watch"),
            ("x-github-next-global-id", "1"),
        ];
        let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &headers, QUERY, BG).await;
        assert_eq!(h[CACHE_HEADER], TTL_HIT);
        assert_eq!(up.sent(), 4);
    }

    #[tokio::test]
    async fn a_gh_query_that_accepts_gzip_is_sent_plain_kept_and_given_again() {
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        let gzip = [("accept-encoding", "gzip")];
        let (status, h, first) = send(&mut svc, Method::POST, "/graphql", &gzip, QUERY, BG).await;
        assert_eq!(status, StatusCode::OK);
        assert!(h.get("content-encoding").is_none(), "{h:?}");
        assert!(first.starts_with(r#"{"data""#), "{first}");
        assert!(up.seen.lock().unwrap()[0].2.get(ACCEPT_ENCODING).is_none(), "GitHub was asked plain");
        assert_eq!(svc.store.counts()["graphql"]["kept"], 1);

        let (_, h, again) = send(&mut svc, Method::POST, "/graphql", &gzip, QUERY, BG).await;
        assert_eq!(h[CACHE_HEADER], TTL_HIT);
        assert_eq!(again, first);
        // and to a caller that did not ask for gzip
        let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(h[CACHE_HEADER], TTL_HIT);
        assert_eq!(up.sent(), 1);

        // a key run's query goes as it came, and GitHub compresses it
        let (_, h, _) = send(&mut svc, Method::POST, "/graphql", &gzip, QUERY, Kind::KeyRun).await;
        assert_eq!(h["content-encoding"], "gzip");
    }

    #[tokio::test]
    async fn a_key_runs_graphql_query_is_not_answered_from_the_cache() {
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        let (_, h, body) = send(&mut svc, Method::POST, "/graphql", &[], QUERY, Kind::KeyRun).await;
        assert_eq!(up.sent(), 2, "the key run went to GitHub");
        assert!(h.get(CACHE_HEADER).is_none());
        assert!(body.contains(r#""n":2"#), "{body}");
        // and a key run's answer is not kept for anyone
        let up = graphql();
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, Kind::KeyRun).await;
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 2);
    }

    #[tokio::test]
    async fn a_graphql_answer_with_errors_is_not_kept() {
        // a partial answer: data, and errors beside it
        let up = Fake::new(|_, _, n| {
            let body = r#"{"data":{"viewer":{"login":"octocat"}},"errors":[{"type":"RATE_LIMITED"}]}"#;
            answer(StatusCode::OK, &[], body.into(), n)
        });
        let mut svc = layer(&store(CacheOptions::default()), "t").layer(up.clone());
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        send(&mut svc, Method::POST, "/graphql", &[], QUERY, BG).await;
        assert_eq!(up.sent(), 2);
        assert_eq!(svc.store.counts()["graphql"]["kept"], 0);
    }

    #[tokio::test]
    async fn no_cache_passes_everything_on() {
        let up = github();
        let mut svc = layer(&store(CacheOptions::off()), "t").layer(up.clone());
        send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        send(&mut svc, Method::GET, "/user", &[], "", BG).await;
        assert_eq!(up.if_none_match(1), None);
    }

    fn per_caller(store: &Arc<CacheStore>) -> CacheLayer {
        CacheLayer::per_caller(store.clone(), Arc::new(Book::default()))
    }

    #[tokio::test]
    async fn per_caller_a_rest_answer_is_kept_under_the_callers_own_token() {
        let shared = store(CacheOptions::default());
        let up = github();
        let mut svc = per_caller(&shared).layer(up.clone());
        let a = [("authorization", "token caller-a")];
        let b = [("authorization", "Bearer caller-b")];
        assert_eq!(send(&mut svc, Method::GET, "/user", &a, "", BG).await.2, "answer 1");
        let (_, h, body) = send(&mut svc, Method::GET, "/user", &b, "", BG).await;
        assert_eq!(up.if_none_match(1), None, "b has nothing kept, so nothing to revalidate");
        assert_eq!(body, "answer 2");
        assert!(h.get(CACHE_HEADER).is_none());
        // no token is a caller of its own: it is not given a's answer either
        assert_eq!(send(&mut svc, Method::GET, "/user", &[], "", BG).await.2, "answer 3");
        assert_eq!(up.if_none_match(2), None);
        // each revalidates its own
        let (_, h, body) = send(&mut svc, Method::GET, "/user", &a, "", BG).await;
        assert_eq!(body, "answer 1");
        assert_eq!(h[CACHE_HEADER], REVALIDATED);
        assert_eq!(send(&mut svc, Method::GET, "/user", &b, "", BG).await.2, "answer 2");
        assert_eq!(shared.counts()["rest"]["kept"], 3);
        let shown = format!("{shared:?} {:?}", per_caller(&shared));
        assert!(!shown.contains("caller-a") && !shown.contains("caller-b"), "{shown}");
    }

    #[tokio::test]
    async fn per_caller_a_graphql_answer_is_never_given_to_another_token() {
        let up = graphql();
        let mut svc = per_caller(&store(CacheOptions::default())).layer(up.clone());
        let a = [("authorization", "token caller-a")];
        let b = [("authorization", "token caller-b")];
        let (_, _, first) = send(&mut svc, Method::POST, "/graphql", &a, QUERY, BG).await;
        // within the TTL, b's same query still goes to GitHub, under b's token
        let (_, h, other) = send(&mut svc, Method::POST, "/graphql", &b, QUERY, BG).await;
        assert_eq!(up.sent(), 2);
        assert!(h.get(CACHE_HEADER).is_none(), "{h:?}");
        assert_ne!(first, other);
        // and a's repeat is a's own hit
        let (_, h, again) = send(&mut svc, Method::POST, "/graphql", &a, QUERY, BG).await;
        assert_eq!(up.sent(), 2);
        assert_eq!((h[CACHE_HEADER].to_str().unwrap(), again.as_str()), (TTL_HIT, first.as_str()));
    }
}
