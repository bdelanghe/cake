//! Pool: background reads of the owners the hub has a GitHub App installation for go under that
//! installation's token, so they spend the App's rate limit and not the user's. Writes always go
//! under the user's token.
//!
//! - **Which requests.** Only a background caller's (Who's [`Caller::kind`]; a key run never), and
//!   only one that cannot write ([`may_write`]): a REST `GET` or `HEAD` of `/repos/{owner}/…` or
//!   `/orgs/{owner}…` ([`path_owner`]) with `owner` a pool's (in any case), or a GraphQL query
//!   (`POST /graphql`, not a mutation) that names a pool's owner in [`POOL_HEADER`]. Never
//!   `/user`, `/notifications`, `/search/…`, a path with no owner, or GraphQL without the header:
//!   an installation token has no "viewer" and no `@me`. [`POOL_HEADER`] is taken off every
//!   request and never reaches GitHub; a write that sends it goes under the user's token.
//! - **Minting.** A pool's token comes from its command: the program and its first arguments,
//!   with the owner appended, run with no shell; the first line it prints is the token, which
//!   must look like one ([`is_token`]). It is kept in memory only, marked sensitive on the header
//!   it rides in, and never logged or printed. It is made again after [`MINT_EVERY`], or once
//!   when GitHub answers a pool request 401 (and a `GET` is then sent once more under the new
//!   one). At most one mint runs per owner at a time; a command that runs past [`MINT_TIMEOUT`]
//!   is stopped. When minting fails, the request goes under the user's token as it would with no
//!   pool, the reason (never the token) is said on stderr, and the command is not run again for
//!   [`MINT_RETRY`].
//! - **Kept apart.** Each pool is a [`TokenId`] of its own ([`TokenId::pool`]): the Budget keeps
//!   its rate-limit pools and loop counts apart (and never runs `--on-reserve` for one), the
//!   cache keeps its answers apart, and Pace gives it a queue of its own, so a pool at its reserve
//!   or held never refuses or holds the user's requests. `/_cake/spend` shows each pool's last
//!   hour under `pools`, by owner, to every caller, and leaves its calls out of the user's totals.
//!
//! In a passthrough stack ([`super::passthrough_stack_with_pools`]) every background caller's
//! reads of a pool's owners go under the pool's token, whatever token the caller sent: configure
//! a pool there only where every caller may read what the installation can.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io::Read;
use std::process::Stdio;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::{HeaderValue, Method, Request, Response, StatusCode};
use tower_layer::Layer;
use tower_service::Service;

use super::budget::peek_body;
use super::cache::TokenId;
use super::pace::may_write;
use super::spend::Book;
use super::who::Caller;
use super::{Body, BoxFuture, ByHub, full};
use crate::reserve::Caller as Kind;

/// The header a GraphQL query names a pool's owner in. Never forwarded.
pub const POOL_HEADER: &str = "x-cake-pool";

/// How long a minted token is used before it is made again (an installation token lasts an hour).
pub const MINT_EVERY: Duration = Duration::from_secs(50 * 60);

/// How long a mint command may run before it is stopped.
pub const MINT_TIMEOUT: Duration = Duration::from_secs(30);

/// After a mint fails, how long that pool's requests go under the user's token before the
/// command is run again.
pub const MINT_RETRY: Duration = Duration::from_secs(30);

/// At most this much of a mint command's output is read.
const MINT_OUTPUT_MAX: u64 = 64 * 1024;

/// The pools the hub is given: each owner, and the program and first arguments that mint its
/// token.
pub type PoolCommands = Vec<(String, Vec<String>)>;

/// The owner a REST path reads under: `owner` of `/repos/{owner}/{repo}…` or `/orgs/{owner}…`;
/// none for any other path.
pub fn path_owner(path: &str) -> Option<&str> {
    let mut parts = path.strip_prefix('/')?.split('/');
    let kind = parts.next()?;
    let owner = parts.next().filter(|o| !o.is_empty())?;
    match kind {
        "orgs" => Some(owner),
        "repos" => parts.next().filter(|repo| !repo.is_empty()).map(|_| owner),
        _ => None,
    }
}

/// Whether `t` looks like a GitHub token: it starts `gh`, is 20 to 2048 characters long, all of
/// them `A-Z`, `a-z`, `0-9`, `_`, `.` or `-`.
pub fn is_token(t: &str) -> bool {
    t.starts_with("gh")
        && (20..=2048).contains(&t.len())
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// What a pool request carries on its extensions, for the layers below: the pool's identity, and
/// the `Authorization` Forward sends it under. Its `Debug` hides the token.
#[derive(Clone)]
pub(super) struct PoolAuth {
    pub(super) id: TokenId,
    value: HeaderValue,
    /// which mint the token came from, so a 401 makes it again only once
    generation: u64,
}

impl PoolAuth {
    /// The `Authorization` value: `token …`, marked sensitive.
    pub(super) fn header(&self) -> &HeaderValue {
        &self.value
    }
}

impl std::fmt::Debug for PoolAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolAuth").field("token", &"(set)").finish()
    }
}

/// One pool's minted token, as last made.
#[derive(Default)]
struct Minted {
    value: Option<HeaderValue>,
    at: Option<Instant>,
    generation: u64,
    /// when the last mint failed, while no token has been made since
    failed: Option<Instant>,
}

/// One owner's pool.
struct Pool {
    owner: String,
    id: TokenId,
    command: Vec<String>,
    /// held while a mint runs: one at a time per owner
    minted: tokio::sync::Mutex<Minted>,
}

impl Pool {
    fn auth(&self, value: HeaderValue, generation: u64) -> PoolAuth {
        PoolAuth {
            id: self.id,
            value,
            generation,
        }
    }

    /// The pool's token, minted when there is none or it is older than [`MINT_EVERY`]. With
    /// `stale`, the generation GitHub just answered 401 to: unless a newer one has been made
    /// since, it is made again now. None when minting failed (or failed less than [`MINT_RETRY`]
    /// ago): the request then goes under the user's token.
    async fn token(&self, stale: Option<u64>) -> Option<PoolAuth> {
        let mut m = self.minted.lock().await;
        if stale.is_some_and(|g| g == m.generation) {
            m.value = None;
            m.failed = None;
        }
        let fresh = m.at.is_some_and(|at| at.elapsed() < MINT_EVERY);
        if let (Some(v), true) = (&m.value, fresh) {
            return Some(self.auth(v.clone(), m.generation));
        }
        if m.failed.is_some_and(|at| at.elapsed() < MINT_RETRY) {
            return None;
        }
        let command = self.command.clone();
        let owner = self.owner.clone();
        let minted = tokio::task::spawn_blocking(move || mint(&command, &owner))
            .await
            .unwrap_or_else(|e| Err(format!("the mint did not finish: {e}")));
        match minted {
            Ok(v) => {
                m.generation += 1;
                m.value = Some(v.clone());
                m.at = Some(Instant::now());
                m.failed = None;
                Some(self.auth(v, m.generation))
            }
            Err(why) => {
                cake_core::redacted_eprintln!(
                    "cake hub: pool {}: minting its token failed ({why}); its reads go under the user's token for now",
                    self.owner
                );
                m.value = None;
                m.at = None;
                m.failed = Some(Instant::now());
                None
            }
        }
    }
}

/// Run `command` with `owner` appended and take the token from the first line it prints: the
/// `Authorization` value, marked sensitive. The error says why, never what was printed.
fn mint(command: &[String], owner: &str) -> Result<HeaderValue, String> {
    let Some((program, lead)) = command.split_first() else {
        return Err("no mint command".into());
    };
    // Caller-named by design (`--pool-token-cmd`). Passed back in: PATH, HOME, TMPDIR, LANG,
    // LC_ALL, XDG_CONFIG_HOME, OP_SERVICE_ACCOUNT_TOKEN (the minter's own credential to its
    // vault). The hub's GH_TOKEN and the other token variables are not passed.
    let mut child = cake_core::pinned_tools::caller_program(
        program,
        &["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "XDG_CONFIG_HOME", "OP_SERVICE_ACCOUNT_TOKEN"],
    )
    .map_err(|e| format!("{program} could not run: {e}"))?
        .args(lead)
        .arg(owner)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{program} could not run: {e}"))?;
    let Some(out) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{program}'s output could not be read"));
    };
    // read on a thread of its own, so a command that never closes its output cannot hold the mint
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.take(MINT_OUTPUT_MAX).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + MINT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{program} ran longer than {} seconds and was stopped",
                    MINT_TIMEOUT.as_secs()
                ));
            }
            Err(e) => return Err(format!("{program} could not be waited for: {e}")),
        }
    };
    if !status.success() {
        return Err(format!("{program}: {status}"));
    }
    let wait = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
    let buf = rx
        .recv_timeout(wait)
        .map_err(|_| format!("{program} exited, but its output did not end"))?;
    let first: &[u8] = buf.split(|b| *b == b'\n').next().unwrap_or_default();
    let token = std::str::from_utf8(first).ok().map(str::trim).filter(|t| is_token(t));
    let Some(token) = token else {
        return Err(format!(
            "the first line {program} printed is not a token (gh…, 20 to 2048 of A-Z a-z 0-9 _ . -)"
        ));
    };
    let mut v = HeaderValue::from_str(&format!("token {token}"))
        .map_err(|_| format!("the token {program} printed is not a valid header value"))?;
    v.set_sensitive(true);
    Ok(v)
}

/// Every pool, by its owner in lowercase.
pub struct Pools {
    by_owner: HashMap<String, Arc<Pool>>,
}

// by hand: owners only, never a token
impl std::fmt::Debug for Pools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut owners: Vec<&str> = self.by_owner.values().map(|p| p.owner.as_str()).collect();
        owners.sort_unstable();
        f.debug_struct("Pools").field("owners", &owners).finish()
    }
}

impl Pools {
    /// The pools `commands` names, each shown in `book` under its owner.
    fn new(commands: PoolCommands, book: &Book) -> Self {
        let mut by_owner = HashMap::new();
        for (owner, command) in commands {
            let owner = owner.trim().to_string();
            if owner.is_empty() || command.is_empty() {
                continue;
            }
            let id = TokenId::pool(&owner);
            book.name_pool(&owner, id);
            let pool = Pool {
                owner: owner.clone(),
                id,
                command,
                minted: tokio::sync::Mutex::new(Minted::default()),
            };
            by_owner.insert(owner.to_ascii_lowercase(), Arc::new(pool));
        }
        Pools { by_owner }
    }

    /// The pool `req` may read under, before its body is read (a GraphQL request must still
    /// prove to be a query): see the module. `named` is the request's [`POOL_HEADER`].
    fn route(&self, req: &Request<Body>, named: Option<&HeaderValue>) -> Option<Arc<Pool>> {
        if self.by_owner.is_empty() {
            return None;
        }
        let background = req
            .extensions()
            .get::<Caller>()
            .is_some_and(|c| c.kind == Kind::Background);
        if !background {
            return None;
        }
        let method = req.method();
        let path = req.uri().path();
        let owner = if *method == Method::GET || *method == Method::HEAD {
            path_owner(path)?
        } else if *method == Method::POST && path == "/graphql" {
            named?.to_str().ok()?.trim()
        } else {
            return None;
        };
        self.by_owner.get(&owner.to_ascii_lowercase()).cloned()
    }
}

/// The Pool layer: see the module. Sits between Who (it reads Who's [`Caller`]) and Budget.
#[derive(Debug, Clone)]
pub struct PoolLayer {
    pools: Arc<Pools>,
}

impl PoolLayer {
    /// The pools `commands` names (none: every request passes as it came, less
    /// [`POOL_HEADER`]), each shown in `book`'s `/_cake/spend` under its owner.
    pub fn new(commands: PoolCommands, book: &Book) -> Self {
        PoolLayer {
            pools: Arc::new(Pools::new(commands, book)),
        }
    }
}

impl<S> Layer<S> for PoolLayer {
    type Service = Pooled<S>;

    fn layer(&self, inner: S) -> Pooled<S> {
        Pooled {
            inner,
            pools: self.pools.clone(),
        }
    }
}

/// See [`PoolLayer`].
#[derive(Debug, Clone)]
pub struct Pooled<S> {
    inner: S,
    pools: Arc<Pools>,
}

/// The inner service's call, boxed (as in Pace): a read GitHub answered 401 is sent again
/// through a clone of the service polled ready (the layers below are always ready).
type Sender = Box<dyn FnMut(Request<Body>) -> BoxFuture<Result<Response<Body>, Infallible>> + Send>;

/// A copy of `req` (a GET) to send again, with no body.
fn again(req: &Request<Body>) -> Request<Body> {
    let mut r = Request::new(full(""));
    *r.method_mut() = req.method().clone();
    *r.uri_mut() = req.uri().clone();
    *r.version_mut() = req.version();
    *r.headers_mut() = req.headers().clone();
    *r.extensions_mut() = req.extensions().clone();
    r
}

impl<S> Service<Request<Body>> for Pooled<S>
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
        let inner = std::mem::replace(&mut self.inner, ready);
        // boxed out, so the async block below holds no generic `S` or `S::Future` across an await
        // (rustc #102211)
        let mut first = Some(inner.clone());
        let mut send: Sender = Box::new(move |req: Request<Body>| -> BoxFuture<Result<Response<Body>, Infallible>> {
            let mut s = first.take().unwrap_or_else(|| inner.clone());
            Box::pin(s.call(req))
        });
        // the hub's alone: off every request, a pool's or not
        let named = req.headers_mut().remove(POOL_HEADER);
        let Some(pool) = self.pools.route(&req, named.as_ref()) else {
            return send(req);
        };
        Box::pin(async move {
            let (mut req, body) = match peek_body(req).await {
                Ok(peeked) => peeked,
                Err(bad) => return Ok(bad),
            };
            // a mutation, or a GraphQL body too large or streamed to read, goes as the user's
            if may_write(req.method(), req.uri().path(), body.as_deref()) {
                return send(req).await;
            }
            let Some(auth) = pool.token(None).await else {
                return send(req).await;
            };
            let retry = (*req.method() == Method::GET).then(|| again(&req));
            let generation = auth.generation;
            req.extensions_mut().insert(auth.id);
            req.extensions_mut().insert(auth);
            let res = match send(req).await {
                Ok(res) => res,
                Err(never) => match never {},
            };
            if res.status() != StatusCode::UNAUTHORIZED || res.extensions().get::<ByHub>().is_some() {
                return Ok(res);
            }
            // GitHub no longer takes the token: make it again, once, and send a GET once more
            let fresh = pool.token(Some(generation)).await;
            let Some(mut retry) = retry else {
                return Ok(res);
            };
            drop(res);
            if let Some(auth) = fresh {
                retry.extensions_mut().insert(auth.id);
                retry.extensions_mut().insert(auth);
            }
            send(retry).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_is_read_from_a_repos_or_orgs_path_only() {
        assert_eq!(path_owner("/repos/o/r"), Some("o"));
        assert_eq!(path_owner("/repos/Octo-Org/r/pulls/7"), Some("Octo-Org"));
        assert_eq!(path_owner("/orgs/o"), Some("o"));
        assert_eq!(path_owner("/orgs/o/repos"), Some("o"));
        assert_eq!(path_owner("/repos/o"), None, "no repo");
        assert_eq!(path_owner("/repos/o/"), None, "an empty repo");
        assert_eq!(path_owner("/repos//r"), None, "an empty owner");
        assert_eq!(path_owner("/orgs/"), None);
        for none in ["/user", "/user/repos", "/notifications", "/search/issues", "/graphql", "/", "", "repos/o/r"] {
            assert_eq!(path_owner(none), None, "{none:?}");
        }
        assert_eq!(path_owner("/users/o/repos"), None, "a user's listing is not an org's");
    }

    #[test]
    fn a_token_must_look_like_one() {
        assert!(is_token("ghs_0123456789abcdefABCDEF"));
        assert!(is_token(&format!("ghs_{}", "a".repeat(2044))));
        assert!(!is_token(&format!("ghs_{}", "a".repeat(2045))), "too long");
        assert!(!is_token("ghs_short"), "too short");
        assert!(!is_token("xyz_0123456789abcdefABCDEF"), "not gh…");
        assert!(!is_token("ghs_0123456789 abcdefABCDEF"), "a space");
        assert!(!is_token("ghs_0123456789abcdef/BCDEF"), "a slash");
        assert!(!is_token(""));
    }

    fn sh(script: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), script.into(), "mint".into()]
    }

    #[test]
    fn a_mint_takes_the_first_line_and_appends_the_owner() {
        let v = mint(&sh(r#"echo "ghs_${1}_0123456789abcdef"; echo second"#), "octo").unwrap();
        assert!(v.is_sensitive());
        assert_eq!(v.to_str().unwrap(), "token ghs_octo_0123456789abcdef");
    }

    #[test]
    fn a_failed_mint_says_why_and_never_what_it_printed() {
        let e = mint(&sh("echo ghs_0123456789abcdefABCDEF; exit 3"), "o").unwrap_err();
        assert!(e.contains("exit"), "{e}");
        assert!(!e.contains("ghs_"), "{e}");
        let e = mint(&sh("echo not-a-token-but-a-secret-0123456789"), "o").unwrap_err();
        assert!(e.contains("not a token"), "{e}");
        assert!(!e.contains("secret"), "{e}");
        assert!(mint(&["/nonexistent/mint".to_string()], "o").unwrap_err().contains("could not run"));
        assert!(mint(&[], "o").is_err());
    }
}
