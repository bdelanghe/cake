//! Forward: sends each request on to GitHub under the hub's own token and streams the answer
//! back.
//!
//! The caller's `Authorization` is dropped and the hub's token set in its place, so a caller
//! needs no token of its own. `Host` is set from the upstream, and hop-by-hop headers (gh sends
//! `Connection: close`) are dropped both ways; everything else (`User-Agent`,
//! `X-Github-Api-Version`, `Accept`, the body) goes on as it came. Bodies stream both ways; only
//! Spend ever reads one, and only a small GraphQL request. The token is never logged and is
//! marked sensitive on the header it rides in.

use std::convert::Infallible;
use std::task::{Context, Poll};

use anyhow::{Result, anyhow, bail};
use http::header::{
    AUTHORIZATION, CONNECTION, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TE, TRAILER,
    TRANSFER_ENCODING, UPGRADE,
};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri, Version};
use http_body_util::BodyExt;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use tower_service::Service;

use super::who::{CALLER_HEADER, KIND_HEADER};
use super::{Body, BoxError, BoxFuture, plain};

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
/// tests), one token. Never fails: an upstream that cannot be reached is a 502 with a plain
/// body.
#[derive(Clone)]
pub struct Forward {
    client: Client<HttpsConnector<HttpConnector>, Body>,
    /// scheme, authority and any path prefix of the upstream, without a trailing `/`
    base: String,
    token: Option<HeaderValue>,
}

// by hand, so the token can never be printed
impl std::fmt::Debug for Forward {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forward")
            .field("base", &self.base)
            .field("token", &self.token.as_ref().map(|_| "(set)"))
            .finish()
    }
}

impl Forward {
    /// Forward to `upstream` (`http` or `https`, with an optional path prefix) with `token`
    /// set as the `Authorization` of every request. Needs a tokio runtime to send.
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
        let client = Client::builder(TokioExecutor::new()).build(https);
        let token = match token {
            Some(t) => {
                let mut v = HeaderValue::from_str(&format!("token {}", t.trim()))
                    .map_err(|_| anyhow!("the GitHub token is not a valid header value"))?;
                v.set_sensitive(true);
                Some(v)
            }
            None => None,
        };
        Ok(Forward { client, base, token })
    }

    /// Where requests go: scheme, host and any path prefix.
    pub fn base(&self) -> &str {
        &self.base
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

impl Service<Request<Body>> for Forward {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        let (mut parts, body) = req.into_parts();
        let target = format!(
            "{}{}",
            self.base,
            parts.uri.path_and_query().map_or("/", |p| p.as_str())
        );
        parts.uri = match target.parse() {
            Ok(u) => u,
            Err(_) => {
                let why = format!("cake hub: cannot forward to {target:?}\n");
                return Box::pin(async move { Ok::<_, Infallible>(plain(StatusCode::BAD_REQUEST, why)) });
            }
        };
        parts.version = Version::HTTP_11;
        strip_hop_by_hop(&mut parts.headers);
        // the client sets Host from the upstream's authority
        parts.headers.remove(HOST);
        parts.headers.remove(AUTHORIZATION);
        parts.headers.remove(CALLER_HEADER);
        parts.headers.remove(KIND_HEADER);
        if let Some(t) = &self.token {
            parts.headers.insert(AUTHORIZATION, t.clone());
        }
        let sent = self.client.request(Request::from_parts(parts, body));
        Box::pin(async move {
            Ok::<_, Infallible>(match sent.await {
                Ok(res) => {
                    let (mut parts, body) = res.into_parts();
                    strip_hop_by_hop(&mut parts.headers);
                    let body = body.map_err(|e| Box::new(e) as BoxError).boxed_unsync();
                    Response::from_parts(parts, body)
                }
                Err(e) => plain(
                    StatusCode::BAD_GATEWAY,
                    format!("cake hub: the upstream could not be reached: {}\n", chain(&e)),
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
    async fn the_token_is_not_in_debug_output() {
        let f = Forward::new("https://api.github.com", Some("ghp_secret")).unwrap();
        let shown = format!("{f:?}");
        assert!(!shown.contains("ghp_secret"), "{shown}");
        assert!(shown.contains("(set)"), "{shown}");
    }
}
