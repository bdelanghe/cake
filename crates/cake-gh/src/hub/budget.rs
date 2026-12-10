//! Budget: keeps the last of each of GitHub's hourly pools for key runs, and stops a caller that
//! is looping.
//!
//! - **What is left.** The last reading of each pool (`core`, `graphql`, `search`, …), from the
//!   `x-ratelimit-resource`, `-limit`, `-remaining` and `-reset` headers of every answer that
//!   passes. The hub reads nothing of its own; a `GET /rate_limit` that passes (it costs nothing)
//!   updates every pool its body names. A reading from a window already over is dropped, and in
//!   one window the lowest `remaining` stands, so a slow answer cannot raise it.
//! - **The reserve.** The rule is [`crate::reserve`]'s, the same one `cake budget` applies. A
//!   background request whose pool has been seen, whose window is not over and which has the
//!   reserve or less left gets a 429 and is never sent. A pool not yet seen (or whose window is
//!   over) is no reason to refuse: the request goes, and its answer says. A key run (Who's
//!   [`Caller::kind`]) is never refused here; GitHub refuses it when the pool is empty.
//! - **Loops.** A background caller (its name and user agent) sending the same method and path
//!   with its query (for a small GraphQL request, the same body) more than `loop_limit` times in
//!   [`LOOP_WINDOW`] gets a 429 that says it is looping and names the request. Refusals do not
//!   count, so a looping caller gets `loop_limit` sends a minute through. Key runs are exempt.
//! - **The event.** The first reading in a reset window that puts a pool at or under its reserve
//!   is said once on stderr and, with `--on-reserve`, runs that command with the pool's name,
//!   remaining and reset (Unix seconds) as its last three arguments, on a thread of its own: no
//!   request waits for it.
//!
//! Each refusal is written into the spend [`Book`] with `refused: "reserve"` or `"loop"`.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{ACCEPT, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower_layer::Layer;
use tower_service::Service;

use super::spend::{Book, Entry, Rate, SPEND_PATH, graphql_operation, peek_graphql, rate};
use super::who::Caller;
use super::{Body, BoxFuture, full, now, plain};
use crate::reserve::{Caller as Kind, Pool, Verdict, reserve_of, verdict};

/// GitHub's own reading of every pool; free, and read only when a caller asks.
pub const RATE_LIMIT_PATH: &str = "/rate_limit";

/// How many times a minute a background caller may send one request, unless told otherwise.
pub const LOOP_LIMIT: usize = 20;

/// The window the loop limit counts over.
pub const LOOP_WINDOW: Duration = Duration::from_secs(60);

/// Two resets closer than this, in seconds, are the same window (windows are an hour apart).
const SAME_WINDOW: u64 = 60;

/// Past this many requests being counted for loops, the ones idle for a window are forgotten.
const LOOP_KEYS: usize = 10_000;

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

/// The request a loop is counted by: who (name and user agent), the method, the path with its
/// query, and the body when it was read (a small GraphQL request).
pub fn loop_key(caller: &Caller, method: &Method, target: &str, body: Option<&[u8]>) -> u64 {
    let mut h = DefaultHasher::new();
    (&caller.label, &caller.agent, method.as_str(), target, body).hash(&mut h);
    h.finish()
}

fn same_window(a: u64, b: u64) -> bool {
    a.abs_diff(b) < SAME_WINDOW
}

#[derive(Debug, Default)]
struct State {
    /// the last reading of each pool, by GitHub's name
    pools: HashMap<String, Pool>,
    /// the reset of the window each pool's reserve was last announced in
    announced: HashMap<String, u64>,
    /// when each request (by [`loop_key`]) was sent, within the last window
    recent: HashMap<u64, VecDeque<Instant>>,
}

/// What the Budget layer knows, shared by every connection: the pools as last seen, and the
/// requests sent in the last minute.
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

    /// Take in one reading of a pool. Returns the pool when this is the first reading in its
    /// window that puts it at or under the reserve (the one to announce).
    pub fn see(&self, p: Pool) -> Option<Pool> {
        if p.limit == 0 {
            return None;
        }
        let mut st = self.lock();
        let kept = match st.pools.get(&p.name) {
            Some(old) if same_window(old.reset, p.reset) => {
                if p.remaining >= old.remaining {
                    return None;
                }
                Pool {
                    reset: old.reset.max(p.reset),
                    ..p
                }
            }
            Some(old) if p.reset < old.reset => return None,
            _ => p,
        };
        st.pools.insert(kept.name.clone(), kept.clone());
        if verdict(&kept, Kind::Background) == Verdict::Go {
            return None;
        }
        if st.announced.get(&kept.name).is_some_and(|r| same_window(*r, kept.reset)) {
            return None;
        }
        st.announced.insert(kept.name.clone(), kept.reset);
        Some(kept)
    }

    /// The pool `resource` as last seen, when it is kept for key runs at `now`: seen, its window
    /// not over, and the reserve or less left.
    pub fn held(&self, resource: &str, now: u64) -> Option<Pool> {
        let st = self.lock();
        let p = st.pools.get(resource)?;
        (p.reset > now && verdict(p, Kind::Background) != Verdict::Go).then(|| p.clone())
    }

    /// Count one send of request `key` at `at`. None while it was sent fewer than `loop_limit`
    /// times in the last [`LOOP_WINDOW`] (and this send is counted); else how long until the
    /// oldest of those leaves the window (and this send is not counted).
    pub fn looping(&self, key: u64, at: Instant) -> Option<Duration> {
        if self.loop_limit == 0 {
            return None;
        }
        let mut st = self.lock();
        if st.recent.len() > LOOP_KEYS {
            st.recent
                .retain(|_, q| q.back().is_some_and(|t| at.duration_since(*t) < LOOP_WINDOW));
        }
        let q = st.recent.entry(key).or_default();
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
    /// thread of its own, never waited for by a request.
    pub fn announce(&self, p: &Pool) {
        eprintln!("cake hub: {}", reserve_message(p));
        let Some(cmd) = self.on_reserve.clone() else {
            return;
        };
        let args = [p.name.clone(), p.remaining.to_string(), p.reset.to_string()];
        std::thread::spawn(move || {
            let Some((program, lead)) = cmd.split_first() else {
                return;
            };
            let ran = std::process::Command::new(program)
                .args(lead)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status();
            match ran {
                Ok(s) if s.success() => {}
                Ok(s) => eprintln!("cake hub: --on-reserve {program}: {s}"),
                Err(e) => eprintln!("cake hub: --on-reserve {program} could not run: {e}"),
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
    r
}

/// The spend line of a refused request.
fn refused(caller: Caller, method: &Method, path: String, op: Option<String>, rate: Rate, why: &str) -> Entry {
    Entry {
        ts: now(),
        caller,
        method: method.to_string(),
        path,
        op,
        status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
        rate,
        ms: 0,
        refused: Some(why.to_string()),
        cache: None,
    }
}

/// The Budget layer: see the module. Sits between Who (it reads Who's [`Caller`]) and Spend.
#[derive(Debug, Clone)]
pub struct BudgetLayer {
    limits: Arc<Limits>,
    book: Arc<Book>,
}

impl BudgetLayer {
    pub fn new(limits: Arc<Limits>, book: Arc<Book>) -> Self {
        BudgetLayer { limits, book }
    }
}

impl<S> Layer<S> for BudgetLayer {
    type Service = Budget<S>;

    fn layer(&self, inner: S) -> Budget<S> {
        Budget {
            inner,
            limits: self.limits.clone(),
            book: self.book.clone(),
        }
    }
}

/// See [`BudgetLayer`].
#[derive(Debug, Clone)]
pub struct Budget<S> {
    inner: S,
    limits: Arc<Limits>,
    book: Arc<Book>,
}

impl<S> Service<Request<Body>> for Budget<S>
where
    S: Service<Request<Body>, Response = Response<Body>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = BoxFuture<Result<Response<Body>, S::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        // the service polled ready is the one that is called; a clone stays for the next call
        let ready = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, ready);
        if req.uri().path() == SPEND_PATH {
            return Box::pin(inner.call(req));
        }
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
            let (req, body): (Request<Body>, Option<Bytes>) = match peek_graphql(req).await {
                Ok(peeked) => peeked,
                Err(bad) => return Ok(bad),
            };
            if caller.kind == Kind::Background {
                if let Some(p) = resource_of(&method, &path).and_then(|r| limits.held(r, now())) {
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
                    let op = body.as_deref().and_then(graphql_operation);
                    book.record(refused(caller, &method, path, op, seen, "reserve"));
                    return Ok(refusal(as_json, &message, details, p.reset.saturating_sub(now())));
                }
                let key = loop_key(&caller, &method, &target, body.as_deref());
                if let Some(wait) = limits.looping(key, Instant::now()) {
                    let op = body.as_deref().and_then(graphql_operation);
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
                    book.record(refused(caller, &method, path, op, Rate::default(), "loop"));
                    return Ok(refusal(as_json, &message, details, wait.as_secs_f64().ceil() as u64));
                }
            }
            let res: Response<Body> = match inner.call(req).await {
                Ok(r) => r,
                Err(e) => return Err::<Response<Body>, S::Error>(e),
            };
            let mut crossed: Vec<Pool> = pool_of(&rate(res.headers()))
                .and_then(|p| limits.see(p))
                .into_iter()
                .collect();
            let res = if method == Method::GET && path == RATE_LIMIT_PATH && res.status().is_success() {
                let (parts, body) = res.into_parts();
                let bytes = match body.collect().await {
                    Ok(c) => c.to_bytes(),
                    Err(e) => {
                        let why = format!("cake hub: GitHub's rate limit answer could not be read: {e}\n");
                        return Ok(plain(StatusCode::BAD_GATEWAY, why));
                    }
                };
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    crossed.extend(rate_limit_pools(&v).into_iter().filter_map(|p| limits.see(p)));
                }
                Response::from_parts(parts, full(bytes))
            } else {
                res
            };
            for p in &crossed {
                limits.announce(p);
            }
            Ok(res)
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
        assert_eq!(l.held("core", reset - 100), None, "not seen");
        assert_eq!(l.see(pool("core", 1501, reset)), None);
        assert_eq!(l.held("core", reset - 100), None, "over the reserve");
        assert_eq!(l.see(pool("core", 1500, reset)), Some(pool("core", 1500, reset)), "announced");
        assert_eq!(l.held("core", reset - 100), Some(pool("core", 1500, reset)));
        assert_eq!(l.held("core", reset), None, "the window is over");
        assert_eq!(l.held("graphql", reset - 100), None);
    }

    #[test]
    fn a_late_answer_does_not_raise_what_is_left_and_a_new_window_does() {
        let l = Limits::new(LOOP_LIMIT, None);
        let reset = 1_797_002_411;
        l.see(pool("core", 1400, reset));
        assert_eq!(l.see(pool("core", 1450, reset + 1)), None, "same window, a slower answer");
        assert_eq!(l.held("core", reset - 100).unwrap().remaining, 1400);
        assert_eq!(l.see(pool("core", 4999, reset - 3600)), None, "a window already over");
        assert_eq!(l.held("core", reset - 100).unwrap().remaining, 1400);
        assert_eq!(l.see(pool("core", 4999, reset + 3600)), None, "a new window, well over the reserve");
        assert_eq!(l.held("core", reset + 100), None);
    }

    #[test]
    fn the_reserve_is_announced_once_per_window() {
        let l = Limits::new(LOOP_LIMIT, None);
        let reset = 1_797_002_411;
        assert!(l.see(pool("core", 1500, reset)).is_some());
        assert!(l.see(pool("core", 1499, reset)).is_none());
        assert!(l.see(pool("core", 10, reset)).is_none());
        assert!(l.see(pool("graphql", 3, reset)).is_some(), "each pool its own");
        assert!(l.see(pool("core", 1200, reset + 3600)).is_some(), "the next window");
        assert!(l.see(pool("core", 0, 0)).is_none(), "an old window");
        let empty = Pool {
            limit: 0,
            ..pool("odd", 0, reset)
        };
        assert!(l.see(empty).is_none(), "a pool with no limit is no reading");
    }

    #[test]
    fn a_request_sent_more_than_the_limit_in_a_minute_is_looping() {
        let l = Limits::new(3, None);
        let t = Instant::now();
        for i in 0..3 {
            assert_eq!(l.looping(1, t + Duration::from_secs(i)), None);
        }
        let wait = l.looping(1, t + Duration::from_secs(10)).unwrap();
        assert_eq!(wait, Duration::from_secs(50));
        assert_eq!(l.looping(2, t + Duration::from_secs(10)), None, "another request");
        assert_eq!(l.looping(1, t + Duration::from_secs(60)), None, "the first send left the window");
        assert!(Limits::new(0, None).looping(1, t).is_none(), "0 turns it off");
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
        let k = |c: &Caller, m: &Method, t: &str, b: Option<&[u8]>| loop_key(c, m, t, b);
        let base = k(&gh, &Method::GET, "/repos/o/r/pulls/7", None);
        assert_eq!(base, k(&gh, &Method::GET, "/repos/o/r/pulls/7", None));
        assert_ne!(base, k(&other, &Method::GET, "/repos/o/r/pulls/7", None));
        assert_ne!(base, k(&gh, &Method::GET, "/repos/o/r/pulls/7?page=2", None));
        assert_ne!(base, k(&gh, &Method::PATCH, "/repos/o/r/pulls/7", None));
        let q1 = k(&gh, &Method::POST, "/graphql", Some(br#"{"query":"{ a }"}"#));
        let q2 = k(&gh, &Method::POST, "/graphql", Some(br#"{"query":"{ b }"}"#));
        assert_ne!(q1, q2);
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
