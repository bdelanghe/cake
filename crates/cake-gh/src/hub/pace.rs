//! Pace: keeps each token's traffic under GitHub's secondary rate limits, and holds writes while
//! the primary budget is out instead of failing them.
//!
//! Everything is kept per token identity: the [`TokenId`] Budget puts on each request in a
//! passthrough stack, or one identity for a hub that sends everything under its own token. One
//! identity's queue never waits on another's.
//!
//! - **Writes** ([`may_write`]: anything but a `GET`, `HEAD` or `OPTIONS`, and of GraphQL anything
//!   but a query read whole: a mutation, or a body too large or streamed to read) go one at a time,
//!   at least [`PaceOptions::write_gap`] apart, at most [`PaceOptions::writes_per_minute`] in any
//!   minute (GitHub allows 80 content-creating requests a minute; every write is counted). A key
//!   run (Who's [`Caller::kind`]) goes to the front of the queue, still one write at a time.
//! - **Reads** go one at a time upstream per identity ([`PaceOptions::reads`], default [`READS`]):
//!   GitHub asks that one token's requests be sent serially, not concurrently, to stay under its
//!   secondary limit. A read never waits on a write, which has its own queue.
//! - **Points.** GitHub's secondary limit counts points a minute: 2000 for GraphQL, 900 for REST;
//!   a query or a REST read is 1 point, a mutation or a REST write 5. Each request is charged
//!   before it is sent, against [`GRAPHQL_POINTS`] and [`REST_POINTS`] (a little under GitHub's),
//!   and waits while its minute is full.
//! - **Secondary limit.** An answer of 403 or 429 with `Retry-After`, or one that says it is a
//!   secondary rate limit, is given back to its caller as it came, and nothing more of that
//!   identity's goes upstream until `Retry-After` (else `x-ratelimit-reset` when nothing is left,
//!   else [`SECONDARY_HOLD`]). Never retried. A read that would wait more than [`READ_WAIT_MAX`]
//!   gets the hub's own 429 with `Retry-After` instead; a write always waits.
//! - **Primary budget out.** A write Budget lets through at the reserve ([`Reserved`]), or one
//!   GitHub answers 403 or 429 with `x-ratelimit-remaining: 0` (and no `Retry-After`), is held,
//!   in order, until `x-ratelimit-reset`, then sent (again): GitHub did not act on a request it
//!   refused for its rate limit. A write whose body was not kept (over [`BODY_MAX`], or streamed)
//!   cannot be sent again: its answer goes back. Reads still get Budget's 429 at the reserve.
//! - **`held`.** `/_cake/spend` has a `held` field: the asker's own identity's held writes, the
//!   oldest one's age, and when the hold ends (`reset`, Unix seconds, and `reset_at`, ISO).
//!
//! Where it sits: below Cache, so an answer the cache gives itself never waits; above Spend, so
//! each call is logged once it is sent, with its own time.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{CONTENT_ENCODING, CONTENT_LENGTH, HeaderValue, RETRY_AFTER};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, oneshot};
use tower_layer::Layer;
use tower_service::Service;

use super::budget::{RATE_LIMIT_PATH, peek_body};
use super::cache::{TokenId, graphql_query};
use super::spend::SPEND_PATH;
use super::who::Caller;
use super::{Body, BoxFuture, full, json_response, now, refuse};
use crate::reserve::Caller as Kind;

/// By default, at most this many reads of one identity are upstream at once ([`PaceOptions::reads`]).
pub const READS: usize = 1;

/// GraphQL points one identity may spend a minute (GitHub's secondary limit is 2000).
pub const GRAPHQL_POINTS: u32 = 1800;

/// REST points one identity may spend a minute (GitHub's secondary limit is 900).
pub const REST_POINTS: u32 = 800;

/// How long a secondary limit holds when GitHub does not say.
pub const SECONDARY_HOLD: Duration = Duration::from_secs(60);

/// The longest a read waits behind a hold; past it, the hub answers 429 itself.
pub const READ_WAIT_MAX: Duration = Duration::from_secs(60);

/// The largest answer read for a secondary-limit message, and the largest write body kept to be
/// sent again after a primary reset.
pub const BODY_MAX: u64 = 64 * 1024;

const MINUTE: Duration = Duration::from_secs(60);

/// How writes are paced; see the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaceOptions {
    /// the least time between one identity's write starts
    pub write_gap: Duration,
    /// the most writes one identity starts in any minute
    pub writes_per_minute: usize,
    /// the most reads of one identity upstream at once (at least one)
    pub reads: usize,
}

impl Default for PaceOptions {
    fn default() -> Self {
        PaceOptions {
            write_gap: Duration::from_secs(1),
            writes_per_minute: 80,
            reads: READS,
        }
    }
}

/// Put on a write by Budget when its pool is at the reserve: held here until `reset` (Unix
/// seconds) instead of refused.
#[derive(Debug, Clone, Copy)]
pub struct Reserved {
    pub reset: u64,
}

/// Whether a request may write: anything but a `GET`, `HEAD` or `OPTIONS`, and of a
/// `POST …/graphql` anything but one query read whole (`body`).
pub fn may_write(method: &Method, path: &str, body: Option<&[u8]>) -> bool {
    if *method == Method::GET || *method == Method::HEAD || *method == Method::OPTIONS {
        return false;
    }
    !(*method == Method::POST && path.ends_with("/graphql") && body.and_then(graphql_query).is_some())
}

/// Why GitHub refused an answer for its rate limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limited {
    /// the secondary limit: hold everything this long
    Secondary(Duration),
    /// the primary budget is out until this Unix second
    Primary(u64),
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// Whether an answer of `status` with headers `h` (and `body`, when it was read) is GitHub's rate
/// limit, as of `now` (Unix seconds). A 403 that is neither (no access, say) is none.
pub fn limited(status: StatusCode, h: &HeaderMap, body: Option<&[u8]>, now: u64) -> Option<Limited> {
    if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    let retry = header(h, RETRY_AFTER.as_str()).and_then(|v| v.parse::<u64>().ok());
    let empty = header(h, "x-ratelimit-remaining") == Some("0");
    let reset = header(h, "x-ratelimit-reset").and_then(|v| v.parse::<u64>().ok());
    let says = body.is_some_and(|b| {
        let t = String::from_utf8_lossy(b).to_ascii_lowercase();
        t.contains("secondary rate limit") || t.contains("abuse detection")
    });
    let until_reset = || {
        reset
            .filter(|r| *r > now && empty)
            .map_or(SECONDARY_HOLD, |r| Duration::from_secs(r - now))
    };
    if let Some(s) = retry {
        Some(Limited::Secondary(Duration::from_secs(s)))
    } else if says {
        Some(Limited::Secondary(until_reset()))
    } else if empty {
        Some(Limited::Primary(reset.unwrap_or(now + SECONDARY_HOLD.as_secs())))
    } else if status == StatusCode::TOO_MANY_REQUESTS {
        Some(Limited::Secondary(SECONDARY_HOLD))
    } else {
        None
    }
}

/// Points spent in the last minute.
#[derive(Debug, Default)]
struct Window {
    spent: VecDeque<(Instant, u32)>,
    sum: u32,
}

impl Window {
    fn trim(&mut self, now: Instant) {
        while let Some(&(at, n)) = self.spent.front() {
            if now.duration_since(at) < MINUTE {
                break;
            }
            self.spent.pop_front();
            self.sum -= n;
        }
    }

    /// When `cost` more fits under `limit`; none when it does now.
    fn free_at(&mut self, now: Instant, cost: u32, limit: u32) -> Option<Instant> {
        self.trim(now);
        let mut over = (self.sum + cost).saturating_sub(limit);
        if over == 0 {
            return None;
        }
        for &(at, n) in &self.spent {
            over = over.saturating_sub(n);
            if over == 0 {
                return Some(at + MINUTE);
            }
        }
        None
    }

    fn spend(&mut self, now: Instant, cost: u32) {
        self.spent.push_back((now, cost));
        self.sum += cost;
    }
}

/// A hold: until when, as an instant and as Unix seconds.
#[derive(Debug, Clone, Copy)]
struct Hold {
    until: Instant,
    unix: u64,
}

impl Hold {
    fn after(d: Duration) -> Hold {
        Hold {
            until: Instant::now() + d,
            unix: now() + d.as_secs(),
        }
    }

    /// Until `reset` (Unix seconds), and a second more for the clocks.
    fn until_unix(reset: u64) -> Hold {
        Hold::after(Duration::from_secs(reset.saturating_sub(now()) + 1))
    }

    /// The later of `held` and this.
    fn over(self, held: Option<Hold>) -> Option<Hold> {
        Some(match held {
            Some(h) if h.until >= self.until => h,
            _ => self,
        })
    }
}

/// One request's place in the pacing.
struct Go {
    write: bool,
    graphql: bool,
}

impl Go {
    fn cost(&self) -> u32 {
        if self.write { 5 } else { 1 }
    }
}

#[derive(Default)]
struct State {
    /// the secondary limit: nothing of this identity's goes before
    secondary: Option<Hold>,
    /// the primary budget is out: no write goes before
    primary: Option<Hold>,
    /// a write holds the turn
    busy: bool,
    key_runs: VecDeque<oneshot::Sender<()>>,
    others: VecDeque<oneshot::Sender<()>>,
    last_write: Option<Instant>,
    writes: VecDeque<Instant>,
    graphql: Window,
    rest: Window,
    /// the writes waiting, by when they came
    waiting: BTreeMap<u64, Instant>,
    next: u64,
}

fn later(at: &mut Option<Instant>, now: Instant, t: Instant) {
    if t > now {
        *at = Some(at.map_or(t, |a| a.max(t)));
    }
}

impl State {
    /// When `go` may be sent; none when it may now.
    fn clear(&mut self, now: Instant, go: &Go, o: &PaceOptions) -> Option<Instant> {
        if self.secondary.is_some_and(|h| h.until <= now) {
            self.secondary = None;
        }
        if self.primary.is_some_and(|h| h.until <= now) {
            self.primary = None;
        }
        let mut at = None;
        if let Some(h) = self.secondary {
            later(&mut at, now, h.until);
        }
        if go.write {
            if let Some(h) = self.primary {
                later(&mut at, now, h.until);
            }
            if let Some(l) = self.last_write {
                later(&mut at, now, l + o.write_gap);
            }
            while self.writes.front().is_some_and(|w| now.duration_since(*w) >= MINUTE) {
                self.writes.pop_front();
            }
            if self.writes.len() >= o.writes_per_minute.max(1) {
                if let Some(&w) = self.writes.front() {
                    later(&mut at, now, w + MINUTE);
                }
            }
        }
        let (window, limit) = if go.graphql {
            (&mut self.graphql, GRAPHQL_POINTS)
        } else {
            (&mut self.rest, REST_POINTS)
        };
        if let Some(t) = window.free_at(now, go.cost(), limit) {
            later(&mut at, now, t);
        }
        at
    }

    fn start(&mut self, now: Instant, go: &Go) {
        if go.write {
            self.last_write = Some(now);
            self.writes.push_back(now);
        }
        let window = if go.graphql { &mut self.graphql } else { &mut self.rest };
        window.spend(now, go.cost());
    }

    fn idle(&self) -> bool {
        !self.busy && self.waiting.is_empty() && self.secondary.is_none() && self.primary.is_none()
    }
}

/// One identity's queue.
struct Lane {
    reads: Arc<Semaphore>,
    state: Mutex<State>,
}

impl Lane {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hand the write turn to the next waiting write, key runs first; or free it.
    fn release(&self) {
        let mut s = self.lock();
        loop {
            let next = match s.key_runs.pop_front() {
                Some(t) => Some(t),
                None => s.others.pop_front(),
            };
            match next {
                Some(tx) => {
                    if tx.send(()).is_ok() {
                        return;
                    }
                }
                None => {
                    s.busy = false;
                    return;
                }
            }
        }
    }

    /// Hold this identity at a limit GitHub answered with.
    fn hold(&self, l: Limited) {
        let mut s = self.lock();
        match l {
            Limited::Secondary(d) => s.secondary = Hold::after(d).over(s.secondary),
            Limited::Primary(reset) => s.primary = Hold::until_unix(reset).over(s.primary),
        }
    }

    /// The `held` view of this identity.
    fn report(&self, at: Instant) -> Value {
        let s = self.lock();
        let hold = [s.secondary, s.primary]
            .into_iter()
            .flatten()
            .filter(|h| h.until > at)
            .max_by_key(|h| h.until);
        let oldest = s.waiting.values().min().map(|w| at.duration_since(*w).as_secs());
        json!({
            "writes": s.waiting.len(),
            "oldest_secs": oldest,
            "reset": hold.map(|h| h.unix),
            "reset_at": hold.map(|h| iso(h.unix)),
        })
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` of Unix seconds.
fn iso(unix: u64) -> String {
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        crate::shop::iso_day(unix),
        unix % 86_400 / 3600,
        unix % 3600 / 60,
        unix % 60
    )
}

/// The write turn, held: handed on when dropped.
struct Turn(Arc<Lane>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// A place in the write queue: when dropped before its turn came, it gives up the place, and a
/// turn handed to it just then is handed on.
struct Queued {
    rx: Option<oneshot::Receiver<()>>,
    lane: Arc<Lane>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        if let Some(mut rx) = self.rx.take() {
            rx.close();
            if rx.try_recv().is_ok() {
                self.lane.release();
            }
        }
    }
}

/// Wait for the write turn, at the front when `key_run`.
async fn turn(lane: Arc<Lane>, key_run: bool) -> Turn {
    let rx = {
        let mut s = lane.lock();
        if s.busy {
            let (tx, rx) = oneshot::channel();
            if key_run {
                s.key_runs.push_back(tx);
            } else {
                s.others.push_back(tx);
            }
            Some(rx)
        } else {
            s.busy = true;
            None
        }
    };
    if let Some(rx) = rx {
        let mut q = Queued {
            rx: Some(rx),
            lane: lane.clone(),
        };
        if let Some(rx) = q.rx.as_mut() {
            // a sender is only dropped unsent when its receiver is gone, so this is the turn
            let _ = rx.await;
        }
        q.rx = None;
    }
    Turn(lane)
}

/// A write counted as waiting, until dropped.
struct Waiting {
    lane: Arc<Lane>,
    id: u64,
}

impl Waiting {
    fn new(lane: &Arc<Lane>) -> Waiting {
        let mut s = lane.lock();
        let id = s.next;
        s.next += 1;
        s.waiting.insert(id, Instant::now());
        Waiting { lane: lane.clone(), id }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.lane.lock().waiting.remove(&self.id);
    }
}

/// Wait until `go` may be sent, and charge it. A read that would wait past [`READ_WAIT_MAX`]
/// behind a secondary hold is told how many seconds are left instead.
async fn clear(lane: &Lane, go: &Go, o: &PaceOptions) -> Result<(), u64> {
    loop {
        let at = {
            let mut s = lane.lock();
            let now = Instant::now();
            if !go.write {
                if let Some(h) = s.secondary {
                    if h.until > now + READ_WAIT_MAX {
                        return Err(h.until.duration_since(now).as_secs_f64().ceil() as u64);
                    }
                }
            }
            match s.clear(now, go, o) {
                None => {
                    s.start(now, go);
                    return Ok(());
                }
                Some(at) => at,
            }
        };
        tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
    }
}

/// Every identity's queue.
pub struct Lanes {
    lanes: Mutex<HashMap<Option<TokenId>, Arc<Lane>>>,
    /// each lane's reads at once
    reads: usize,
}

impl Default for Lanes {
    fn default() -> Self {
        Lanes::new(READS)
    }
}

/// Past this many identities, idle ones are let go.
const LANES_MAX: usize = 1024;

impl Lanes {
    /// Lanes whose reads go at most `reads` at a time (at least one).
    pub fn new(reads: usize) -> Self {
        Lanes {
            lanes: Mutex::default(),
            reads: reads.max(1),
        }
    }

    fn get(&self, who: Option<TokenId>) -> Arc<Lane> {
        let mut m = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
        if m.len() >= LANES_MAX && !m.contains_key(&who) {
            m.retain(|_, l| Arc::strong_count(l) > 1 || !l.lock().idle());
        }
        m.entry(who)
            .or_insert_with(|| {
                Arc::new(Lane {
                    reads: Arc::new(Semaphore::new(self.reads)),
                    state: Mutex::new(State::default()),
                })
            })
            .clone()
    }

    /// The `held` view of `who`.
    pub fn report(&self, who: Option<TokenId>) -> Value {
        self.get(who).report(Instant::now())
    }
}

/// The Pace layer: see the module. Sits between Cache and Spend.
#[derive(Clone, Default)]
pub struct PaceLayer {
    lanes: Arc<Lanes>,
    o: PaceOptions,
}

impl PaceLayer {
    pub fn new(o: PaceOptions) -> Self {
        PaceLayer {
            lanes: Arc::new(Lanes::new(o.reads)),
            o,
        }
    }
}

impl<S> Layer<S> for PaceLayer {
    type Service = Pace<S>;

    fn layer(&self, inner: S) -> Pace<S> {
        Pace {
            inner,
            lanes: self.lanes.clone(),
            o: self.o,
        }
    }
}

/// See [`PaceLayer`].
#[derive(Clone)]
pub struct Pace<S> {
    inner: S,
    lanes: Arc<Lanes>,
    o: PaceOptions,
}

/// The inner service's call, boxed and callable again (a write held for a primary reset is sent
/// twice): what the Pace's future holds in place of `S` and `S::Future`.
type Sender = Box<dyn FnMut(Request<Body>) -> BoxFuture<Result<Response<Body>, Infallible>> + Send>;

/// `/_cake/spend` with the asker's `held` added.
async fn with_held(res: Response<Body>, held: Value) -> Response<Body> {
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
            v["held"] = held;
            json_response(&v)
        }
        _ => Response::from_parts(parts, full(bytes)),
    }
}

/// The answer, with its body read when it is a small, plain 403 or 429 that may say why.
async fn read_limited(res: Response<Body>) -> (Response<Body>, Option<Limited>) {
    let status = res.status();
    if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
        return (res, None);
    }
    let small = res
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .is_some_and(|n| n <= BODY_MAX);
    if !small || res.headers().contains_key(CONTENT_ENCODING) {
        let l = limited(status, res.headers(), None, now());
        return (res, l);
    }
    let (parts, body) = res.into_parts();
    let bytes = match body.collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => Bytes::new(),
    };
    let l = limited(status, &parts.headers, Some(&bytes), now());
    (Response::from_parts(parts, full(bytes)), l)
}

/// A copy of `req` to send again, with `body`.
fn again(req: &Request<Body>, body: &Bytes) -> Request<Body> {
    let mut r = Request::new(full(body.clone()));
    *r.method_mut() = req.method().clone();
    *r.uri_mut() = req.uri().clone();
    *r.version_mut() = req.version();
    *r.headers_mut() = req.headers().clone();
    *r.extensions_mut() = req.extensions().clone();
    r
}

async fn pace(lanes: Arc<Lanes>, o: PaceOptions, req: Request<Body>, mut send: Sender) -> Response<Body> {
    let lane = lanes.get(req.extensions().get::<TokenId>().copied());
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let graphql = method == Method::POST && path.ends_with("/graphql");
    let (req, body) = match peek_body(req).await {
        Ok(peeked) => peeked,
        Err(bad) => return bad,
    };
    let go = Go {
        write: may_write(&method, &path, body.as_deref()),
        graphql,
    };
    if !go.write {
        // the semaphore is never closed
        let _read = lane.reads.clone().acquire_owned().await.ok();
        if let Err(secs) = clear(&lane, &go, &o).await {
            let mut r = refuse(
                StatusCode::TOO_MANY_REQUESTS,
                format!("cake hub: GitHub's secondary rate limit holds this token for {secs} more seconds\n"),
            );
            r.headers_mut().insert(RETRY_AFTER, HeaderValue::from(secs.max(1)));
            return r;
        }
        let (res, l) = read_limited(send(req).await.unwrap_or_else(|never| match never {})).await;
        if let Some(l @ Limited::Secondary(_)) = l {
            lane.hold(l);
        }
        return res;
    }
    let key_run = req.extensions().get::<Caller>().is_some_and(|c| c.kind == Kind::KeyRun);
    let mut waiting = Some(Waiting::new(&lane));
    if let Some(r) = req.extensions().get::<Reserved>() {
        lane.hold(Limited::Primary(r.reset));
    }
    let _turn = turn(lane.clone(), key_run).await;
    // kept to be sent again if GitHub says the budget is out
    let mut next = Some(req);
    loop {
        let _ = clear(&lane, &go, &o).await;
        drop(waiting.take());
        let Some(req) = next.take() else {
            unreachable!("a write is only sent again with its copy")
        };
        let copy = body.as_ref().map(|b| again(&req, b));
        let (res, l) = read_limited(send(req).await.unwrap_or_else(|never| match never {})).await;
        match l {
            Some(l @ Limited::Primary(_)) if copy.is_some() => {
                // GitHub did not act on it: hold it, first in line, until the reset
                lane.hold(l);
                drop(res);
                waiting = Some(Waiting::new(&lane));
                next = copy;
            }
            Some(l) => {
                lane.hold(l);
                return res;
            }
            None => return res,
        }
    }
}

impl<S> Service<Request<Body>> for Pace<S>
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
        // the service polled ready is the one that is called; a clone stays for the next call
        let ready = self.inner.clone();
        let inner = std::mem::replace(&mut self.inner, ready);
        // boxed out, so the async block below holds no generic `S` or `S::Future` across an await
        // (rustc #102211). A write sent again after a primary reset is sent through a clone of the
        // service polled ready: Spend and Forward are always ready.
        let mut first = Some(inner.clone());
        let send: Sender = Box::new(move |req: Request<Body>| -> BoxFuture<Result<Response<Body>, Infallible>> {
            let mut s = first.take().unwrap_or_else(|| inner.clone());
            Box::pin(s.call(req))
        });
        let path = req.uri().path();
        if path == SPEND_PATH {
            let held = self.lanes.report(req.extensions().get::<TokenId>().copied());
            let mut send = send;
            let sent = send(req);
            return Box::pin(async move {
                match sent.await {
                    Ok(res) => Ok(with_held(res, held).await),
                    Err(e) => Err(e),
                }
            });
        }
        if path == RATE_LIMIT_PATH {
            let mut send = send;
            return send(req);
        }
        let lanes = self.lanes.clone();
        let o = self.o;
        Box::pin(async move { Ok(pace(lanes, o, req, send).await) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn a_write_is_anything_but_a_read_or_a_whole_query() {
        assert!(!may_write(&Method::GET, "/repos/o/r", None));
        assert!(!may_write(&Method::HEAD, "/repos/o/r", None));
        assert!(may_write(&Method::POST, "/repos/o/r/pulls", Some(b"{}")));
        assert!(may_write(&Method::PATCH, "/repos/o/r/pulls/1", None));
        let q = br#"{"query":"query { viewer { login } }"}"#;
        let m = br#"{"query":"mutation { addComment(input: {}) { clientMutationId } }"}"#;
        assert!(!may_write(&Method::POST, "/graphql", Some(q)));
        assert!(may_write(&Method::POST, "/graphql", Some(m)));
        assert!(may_write(&Method::POST, "/graphql", None), "a body not read may write");
    }

    #[test]
    fn githubs_rate_limit_answers_are_told_from_other_refusals() {
        let now = 1_000;
        let s = StatusCode::FORBIDDEN;
        assert_eq!(limited(StatusCode::OK, &headers(&[("retry-after", "5")]), None, now), None);
        assert_eq!(limited(s, &headers(&[]), Some(b"Resource not accessible"), now), None);
        assert_eq!(
            limited(s, &headers(&[("retry-after", "5")]), None, now),
            Some(Limited::Secondary(Duration::from_secs(5)))
        );
        let says = b"You have exceeded a secondary rate limit.";
        assert_eq!(limited(s, &headers(&[]), Some(says), now), Some(Limited::Secondary(SECONDARY_HOLD)));
        let out = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1300")]);
        assert_eq!(limited(s, &out, None, now), Some(Limited::Primary(1300)));
        assert_eq!(limited(s, &out, Some(says), now), Some(Limited::Secondary(Duration::from_secs(300))));
        assert_eq!(
            limited(StatusCode::TOO_MANY_REQUESTS, &headers(&[]), None, now),
            Some(Limited::Secondary(SECONDARY_HOLD))
        );
    }

    #[test]
    fn a_full_minute_frees_up_as_its_oldest_points_age_out() {
        let t = Instant::now();
        let mut w = Window::default();
        assert_eq!(w.free_at(t, 5, 10), None);
        w.spend(t, 5);
        w.spend(t + Duration::from_secs(10), 5);
        assert_eq!(w.free_at(t + Duration::from_secs(20), 1, 10), Some(t + MINUTE));
        assert_eq!(w.free_at(t + MINUTE, 5, 10), None);
    }
}
