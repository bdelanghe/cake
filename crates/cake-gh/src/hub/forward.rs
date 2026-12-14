//! Forward: sends each request on to GitHub under the hub's own token and streams the answer
//! back.
//!
//! The caller's `Authorization` is dropped and the hub's token set in its place, so a caller
//! needs no token of its own. Where a request goes is read from its `Host`, from an allowlist
//! ([`Forward::target`]): api.github.com, and this machine's own names, to the API;
//! uploads.github.com to GitHub's uploads host; any other Host is refused, never sent. The Host
//! that goes on is the upstream's, and hop-by-hop headers (gh sends `Connection: close`) are
//! dropped both ways; everything else (`User-Agent`, `X-Github-Api-Version`, `Accept`, the body)
//! goes on as it came. Bodies stream both ways; only Spend ever reads one, and only a small
//! GraphQL request. The token is never logged and is marked sensitive on the header it rides in.
//!
//! The timeout is a quiet time, not a deadline: the answer's head is given up on (504) only when
//! nothing of the request has moved for that long (so a long upload is never cut off while it
//! moves, and the wait for the head runs from the request body's end), and an answer's body is
//! ended when the upstream sends nothing more of it for that long.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use bytes::Bytes;
use http::header::{
    AUTHORIZATION, CONNECTION, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TE, TRAILER,
    TRANSFER_ENCODING, UPGRADE,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, Version};
use http_body_util::BodyExt;
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use tokio::time::{Instant, Sleep};
use tower_service::Service;

use super::pool::{POOL_HEADER, PoolAuth};
use super::who::{CALLER_HEADER, KIND_HEADER};
use super::{Body, BoxError, BoxFuture, GITHUB, UPSTREAM_TIMEOUT, refuse};

/// GitHub's uploads host (`gh release upload` sends there), where uploads.github.com goes when
/// the upstream is [`GITHUB`].
pub const UPLOADS: &str = "https://uploads.github.com";

/// A Host header's name, lowercased, without its port (`[::1]:8787` is `[::1]`).
fn host_name(host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    match h.strip_prefix('[') {
        Some(rest) => format!("[{}]", rest.split(']').next().unwrap_or("")),
        None => h.split(':').next().unwrap_or("").to_string(),
    }
}

/// Whether a Host names this machine as the hub answers it: `localhost`, `127.0.0.1`, `[::1]`,
/// `github.localhost` or `gh-passthrough.localhost` (the names Caddy serves the hub and the
/// passthrough hub under, passing the Host on unchanged), with any port.
pub fn is_local(host: &str) -> bool {
    matches!(
        host_name(host).as_str(),
        "localhost" | "127.0.0.1" | "[::1]" | "github.localhost" | "gh-passthrough.localhost"
    )
}

/// Drop the hop-by-hop headers: the fixed list, and any the `Connection` header names.
pub fn strip_hop_by_hop(h: &mut HeaderMap) {
    let named: Vec<HeaderName> = h
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|n| HeaderName::from_bytes(n.trim().as_bytes()).ok())
        .collect();
    for n in named {
        h.remove(n);
    }
    for n in [CONNECTION, TE, TRAILER, TRANSFER_ENCODING, UPGRADE, PROXY_AUTHORIZATION, PROXY_AUTHENTICATE] {
        h.remove(n);
    }
    for n in ["keep-alive", "proxy-connection"] {
        h.remove(n);
    }
}

/// The innermost service: one upstream (`https://api.github.com`, or a plain-http fake in
/// tests) and its uploads host, one token. Never fails: what it will not send is refused, an
/// upstream that cannot be reached is a 502 and one that does not answer in time a 504, each
/// with a plain body and marked the hub's own.
#[derive(Clone)]
pub struct Forward {
    client: Client<HttpsConnector<HttpConnector>, Body>,
    /// scheme, authority and any path prefix of the upstream, without a trailing `/`
    base: String,
    /// where uploads.github.com goes: [`UPLOADS`] when the upstream is [`GITHUB`], else the
    /// upstream itself (a test's fake)
    uploads: String,
    token: Option<HeaderValue>,
    /// pass each caller's own `Authorization` on (and set none of the hub's): see
    /// [`Forward::passthrough`]
    caller_token: bool,
    /// how long the exchange may stay quiet: no frame of the request moving and no answer head,
    /// or no more of the answer's body
    timeout: Duration,
}

// by hand, so the token can never be printed
impl std::fmt::Debug for Forward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forward")
            .field("base", &self.base)
            .field("uploads", &self.uploads)
            .field("token", &self.token.as_ref().map(|_| "(set)"))
            .field("caller_token", &self.caller_token)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Forward {
    /// Forward to `upstream` (`http` or `https`, with an optional path prefix) with `token`
    /// set as the `Authorization` of every request, letting each exchange stay quiet for
    /// [`UPSTREAM_TIMEOUT`]. Needs a tokio runtime to send.
    pub fn new(upstream: &str, token: Option<&str>) -> Result<Forward> {
        let uri: Uri = upstream
            .parse()
            .map_err(|e| anyhow!("--upstream {upstream:?} is not a URL: {e}"))?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            bail!("--upstream {upstream:?} needs a scheme and a host, as in https://api.github.com");
        };
        if scheme != "https" && scheme != "http" {
            bail!("--upstream {upstream:?} must be http or https");
        }
        let base = format!("{scheme}://{authority}{}", uri.path().trim_end_matches('/'));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_or_http()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .build(https);
        let token = match token {
            Some(t) => {
                let mut v = HeaderValue::from_str(&format!("token {}", t.trim()))
                    .map_err(|_| anyhow!("the GitHub token is not a valid header value"))?;
                v.set_sensitive(true);
                Some(v)
            }
            None => None,
        };
        let uploads = if base == GITHUB { UPLOADS.to_string() } else { base.clone() };
        Ok(Forward {
            client,
            base,
            uploads,
            token,
            caller_token: false,
            timeout: UPSTREAM_TIMEOUT,
        })
    }

    /// Forward to `upstream` under each caller's own token: the request's `Authorization` goes
    /// on as it came, and the hub holds and sets none. For a proxy that fronts many callers,
    /// each with a token of its own. Use it through [`super::passthrough_stack`], whose cache
    /// keeps answers per caller token; a fixed-token cache in front of it would give one
    /// caller's answers to another.
    pub fn passthrough(upstream: &str) -> Result<Forward> {
        let mut f = Forward::new(upstream, None)?;
        f.caller_token = true;
        Ok(f)
    }

    /// Whether the caller's own token is passed on ([`Forward::passthrough`]).
    pub fn passes_caller_token(&self) -> bool {
        self.caller_token
    }

    /// The same, with `timeout` as the quiet time: an answer's head that has not come `timeout`
    /// after the request's last frame moved is a 504, and an answer's body that sends nothing
    /// for `timeout` is cut off.
    pub fn with_timeout(mut self, timeout: Duration) -> Forward {
        self.timeout = timeout;
        self
    }

    /// Where requests go: scheme, host and any path prefix.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The URL one request goes to, by its `host` from the allowlist: api.github.com and this
    /// machine's own names ([`super::is_local`]) to the upstream, uploads.github.com to the
    /// uploads host; then its path and query. Else the hub's refusal, and nothing is sent:
    /// CONNECT (405); a target that is not a path, `*` and `http://host/…` included (400); no
    /// Host (400); a Host off the list, github.com and the hosts GitHub redirects to among them
    /// (421).
    pub fn target(&self, method: &Method, uri: &Uri, host: Option<&str>) -> Result<String, (StatusCode, String)> {
        if method == Method::CONNECT {
            return Err((StatusCode::METHOD_NOT_ALLOWED, "cake hub: CONNECT is not proxied\n".into()));
        }
        let path = uri
            .path_and_query()
            .map(|p| p.as_str())
            .filter(|p| p.starts_with('/') && uri.scheme().is_none() && uri.authority().is_none());
        let Some(path) = path else {
            let why = format!("cake hub: only a path is forwarded (as in GET /user), not {:?}\n", uri.to_string());
            return Err((StatusCode::BAD_REQUEST, why));
        };
        let base = match host.map(host_name).as_deref() {
            None | Some("") => return Err((StatusCode::BAD_REQUEST, "cake hub: the request has no Host\n".into())),
            Some("api.github.com") => &self.base,
            Some("uploads.github.com") => &self.uploads,
            Some(_) if host.is_some_and(is_local) => &self.base,
            Some(_) => {
                let why = format!(
                    "cake hub: Host {:?} is not one the hub forwards to; it sends api.github.com and uploads.github.com only\n",
                    host.unwrap_or("")
                );
                return Err((StatusCode::MISDIRECTED_REQUEST, why));
            }
        };
        Ok(format!("{base}{path}"))
    }
}

/// An error and its causes, on one line.
fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        s.push_str(&format!(": {c}"));
        cause = c.source();
    }
    s
}

/// When the request's body last moved toward the upstream: the client took a frame of it, or
/// found its end. The wait for the answer's head runs from there.
#[derive(Debug)]
struct Moved(Mutex<Instant>);

impl Moved {
    fn now() -> Arc<Moved> {
        Arc::new(Moved(Mutex::new(Instant::now())))
    }

    fn mark(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn last(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A request body that marks [`Moved`] at each frame the client takes, and at its end.
struct Marked {
    inner: Body,
    moved: Arc<Moved>,
}

impl HttpBody for Marked {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_frame(cx);
        if polled.is_ready() {
            this.moved.mark();
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// An answer's body that ends in an error once the upstream has sent nothing more of it for
/// `wait`; the hub then hangs up on the caller, who sees the answer cut short.
struct Stalls {
    inner: Body,
    wait: Duration,
    quiet: Pin<Box<Sleep>>,
}

impl HttpBody for Stalls {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(frame) => {
                this.quiet.as_mut().reset(Instant::now() + this.wait);
                Poll::Ready(frame)
            }
            Poll::Pending => match this.quiet.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    let why = format!("cake hub: the upstream sent nothing more of the answer for {:?}", this.wait);
                    Poll::Ready(Some(Err(why.into())))
                }
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Service<Request<Body>> for Forward {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        let (mut parts, body) = req.into_parts();
        let host = parts.headers.get(HOST).and_then(|v| v.to_str().ok());
        let target = match self.target(&parts.method, &parts.uri, host) {
            Ok(t) => t,
            Err((status, why)) => return Box::pin(async move { Ok::<_, Infallible>(refuse(status, why)) }),
        };
        parts.uri = match target.parse() {
            Ok(u) => u,
            Err(_) => {
                let why = format!("cake hub: cannot forward to {target:?}\n");
                return Box::pin(async move { Ok::<_, Infallible>(refuse(StatusCode::BAD_REQUEST, why)) });
            }
        };
        parts.version = Version::HTTP_11;
        strip_hop_by_hop(&mut parts.headers);
        // the client sets Host from the upstream's authority
        parts.headers.remove(HOST);
        parts.headers.remove(CALLER_HEADER);
        parts.headers.remove(KIND_HEADER);
        parts.headers.remove(POOL_HEADER);
        // a read the Pool layer chose goes under its App installation token, whatever the stack
        if let Some(pool) = parts.extensions.get::<PoolAuth>() {
            parts.headers.remove(AUTHORIZATION);
            parts.headers.insert(AUTHORIZATION, pool.header().clone());
        } else if !self.caller_token {
            parts.headers.remove(AUTHORIZATION);
            if let Some(t) = &self.token {
                parts.headers.insert(AUTHORIZATION, t.clone());
            }
        }
        let moved = Moved::now();
        let body = Marked {
            inner: body,
            moved: moved.clone(),
        }
        .boxed_unsync();
        // a concrete future (hyper-util's ResponseFuture, Unpin), not a generic one
        let mut sent = self.client.request(Request::from_parts(parts, body));
        let wait = self.timeout;
        Box::pin(async move {
            // the head is given up on only after `wait` in which no frame of the request moved
            let head = loop {
                match tokio::time::timeout_at(moved.last() + wait, &mut sent).await {
                    Ok(head) => break Some(head),
                    Err(_) if moved.last() + wait <= Instant::now() => break None,
                    Err(_) => {}
                }
            };
            Ok::<_, Infallible>(match head {
                Some(Ok(res)) => {
                    let (mut parts, body) = res.into_parts();
                    strip_hop_by_hop(&mut parts.headers);
                    let body = Stalls {
                        inner: body.map_err(|e| Box::new(e) as BoxError).boxed_unsync(),
                        wait,
                        quiet: Box::pin(tokio::time::sleep(wait)),
                    };
                    Response::from_parts(parts, body.boxed_unsync())
                }
                Some(Err(e)) => refuse(
                    StatusCode::BAD_GATEWAY,
                    format!("cake hub: the upstream could not be reached: {}\n", chain(&e)),
                ),
                None => refuse(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!("cake hub: the upstream sent no answer within {wait:?} of the request's last byte\n"),
                ),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hop_by_hop_headers_go_and_the_rest_stay() {
        let mut h = HeaderMap::new();
        h.insert(CONNECTION, "close, x-private-hop".parse().unwrap());
        h.insert("x-private-hop", "1".parse().unwrap());
        h.insert("keep-alive", "timeout=5".parse().unwrap());
        h.insert(TRANSFER_ENCODING, "chunked".parse().unwrap());
        h.insert("user-agent", "GitHub CLI 2.98.0".parse().unwrap());
        h.insert("x-github-api-version", "2022-11-28".parse().unwrap());
        strip_hop_by_hop(&mut h);
        let mut left: Vec<&str> = h.keys().map(|k| k.as_str()).collect();
        left.sort();
        assert_eq!(left, ["user-agent", "x-github-api-version"]);
    }

    #[tokio::test]
    async fn the_upstream_must_be_an_http_url() {
        assert!(Forward::new("api.github.com", None).is_err());
        assert!(Forward::new("ftp://api.github.com", None).is_err());
        let f = Forward::new("https://ghe.example/api/v3/", Some("t")).unwrap();
        assert_eq!(f.base(), "https://ghe.example/api/v3");
        assert_eq!(Forward::new("https://api.github.com", None).unwrap().base(), "https://api.github.com");
    }

    #[tokio::test]
    async fn the_host_picks_the_upstream_from_the_allowlist() {
        let gh = Forward::new(GITHUB, None).unwrap();
        let get = |f: &Forward, target: &str, host: Option<&str>| f.target(&Method::GET, &target.parse().unwrap(), host);
        let q = "/repos/o/r/releases/1/assets?name=x.tar.gz";
        assert_eq!(get(&gh, q, Some("uploads.github.com")).unwrap(), format!("https://uploads.github.com{q}"));
        assert_eq!(get(&gh, q, Some("api.github.com")).unwrap(), format!("https://api.github.com{q}"));
        assert_eq!(get(&gh, "/user", Some("API.GitHub.com:443")).unwrap(), "https://api.github.com/user");
        assert_eq!(get(&gh, "/user", Some("github.localhost:8443")).unwrap(), "https://api.github.com/user");
        assert_eq!(get(&gh, "/user", Some("gh-passthrough.localhost:8180")).unwrap(), "https://api.github.com/user");
        assert_eq!(get(&gh, "/user", Some("127.0.0.1:8787")).unwrap(), "https://api.github.com/user");
        for host in ["github.com", "codeload.github.com", "objects.githubusercontent.com", "api.github.com.evil.example"] {
            let (status, why) = get(&gh, "/x", Some(host)).unwrap_err();
            assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{host}");
            assert!(why.contains(host), "the refusal names the host: {why}");
        }
        assert_eq!(get(&gh, "/user", None).unwrap_err().0, StatusCode::BAD_REQUEST);

        // a test's fake upstream takes both hosts, and the allowlist still holds
        let fake = Forward::new("http://127.0.0.1:9", None).unwrap();
        assert_eq!(get(&fake, q, Some("uploads.github.com")).unwrap(), format!("http://127.0.0.1:9{q}"));
        assert_eq!(get(&fake, "/x", Some("evil.example")).unwrap_err().0, StatusCode::MISDIRECTED_REQUEST);
    }

    #[tokio::test]
    async fn connect_a_star_and_an_absolute_target_are_refused() {
        let gh = Forward::new(GITHUB, None).unwrap();
        let api = Some("api.github.com");
        let connect = gh.target(&Method::CONNECT, &"api.github.com:443".parse().unwrap(), api);
        assert_eq!(connect.unwrap_err().0, StatusCode::METHOD_NOT_ALLOWED);
        let star = gh.target(&Method::OPTIONS, &"*".parse().unwrap(), api);
        assert_eq!(star.unwrap_err().0, StatusCode::BAD_REQUEST);
        let absolute = gh.target(&Method::GET, &"http://evil.example/user".parse().unwrap(), api);
        assert_eq!(absolute.unwrap_err().0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn the_token_is_not_in_debug_output() {
        let f = Forward::new("https://api.github.com", Some("ghp_secret")).unwrap();
        let shown = format!("{f:?}");
        assert!(!shown.contains("ghp_secret"), "{shown}");
        assert!(shown.contains("(set)"), "{shown}");
    }
}
