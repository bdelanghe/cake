//! A blocking client for `cake serve pr --github <where>`. cake holds no credential and sets no
//! `Authorization` header: it talks, in GitHub's own API shape, to a proxy that holds the token and
//! adds it to each request. Where the proxy is:
//! - `--github http://127.0.0.1:PORT` (loopback `http://`) or `--github https://HOST` (anywhere):
//!   that URL, as given;
//! - `--github api` (`gh` is the older spelling), or no `--github`: `--github-api URL`, else the
//!   environment variable `CAKE_GITHUB_API`. With neither, a call fails naming the variable: there
//!   is no default that reaches github.com directly.
//!
//! The API root may be a GitHub Enterprise host's (`https://HOST/api/v3`); its GraphQL is at
//! `https://HOST/api/graphql`.

use anyhow::{Result, bail};
use serde_json::Value;

use crate::{Request, substitute, substitute_path};

/// The environment variable that says where the GitHub-shaped proxy is.
pub const API_ENV: &str = "CAKE_GITHUB_API";

/// `--github api`, or `gh`, its older spelling: the proxy named by `--github-api` or the
/// environment.
pub fn is_api(base: &str) -> bool {
    matches!(base, "api" | "gh")
}

/// The proxy's root URL for `spec` (what `--github` said), with `flag` (`--github-api`) and `env`
/// as the other places it can come from.
pub fn root_for(
    spec: &str,
    flag: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let url = if spec.is_empty() || is_api(spec) {
        match flag
            .map(str::to_string)
            .or_else(|| env(API_ENV))
            .filter(|u| !u.is_empty())
        {
            Some(u) => u,
            None => bail!(
                "no GitHub API URL: cake holds no credential and talks to a proxy that does; set {API_ENV} (or pass --github-api URL) to the proxy's address"
            ),
        }
    } else {
        spec.to_string()
    };
    check_root(&url)?;
    Ok(url.trim_end_matches('/').to_string())
}

/// `http://` only on loopback; `https://` anywhere.
fn check_root(url: &str) -> Result<()> {
    if url.starts_with("https://") {
        return Ok(());
    }
    let Some(rest) = url.strip_prefix("http://") else {
        bail!("{url}: give --github api, https://HOST, or http:// on loopback");
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") || port.parse::<u16>().is_err() {
        bail!(
            "{url}: plain http:// is only for a loopback address with a port (127.0.0.1:N, localhost:N); use https:// for anything else"
        );
    }
    Ok(())
}

/// Where GraphQL is for a REST root: `…/graphql`, but an Enterprise host's REST lives at
/// `https://HOST/api/v3` and its GraphQL at `https://HOST/api/graphql`.
pub fn graphql_url(root: &str) -> String {
    let root = root.trim_end_matches('/');
    match root.strip_suffix("/api/v3") {
        Some(host) => format!("{host}/api/graphql"),
        None => format!("{root}/graphql"),
    }
}

/// Send one request; returns (status, JSON body, `Null` when the body is empty or not JSON). `base`
/// is a `--github` spelling; `api`/`gh` read the environment.
pub fn send(base: &str, req: &Request) -> Result<(u16, Value)> {
    send_to(&root_for(base, None, |k| std::env::var(k).ok())?, req)
}

/// One request to the proxy at `root`, unauthenticated. REST goes to `root/PATH`, GraphQL to
/// [`graphql_url`]. The status is an answer, not an error: a 4xx returns `(status, body)`. Redirects
/// are followed.
pub fn send_to(root: &str, req: &Request) -> Result<(u16, Value)> {
    check_root(root)?;
    let url = if req.path == "/graphql" {
        graphql_url(root)
    } else {
        format!(
            "{}/{}",
            root.trim_end_matches('/'),
            req.path.trim_start_matches('/')
        )
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .user_agent("cake")
        .build()
        .into();
    let mut b = ureq::http::Request::builder()
        .method(req.method.as_str())
        .uri(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    let body = if req.body.is_null() {
        Vec::new()
    } else {
        b = b.header("Content-Type", "application/json");
        req.body.to_string().into_bytes()
    };
    let fail = |e: &dyn std::fmt::Display| anyhow::anyhow!("{} {}: {e}", req.method, req.path);
    let request = b.body(body).map_err(|e| fail(&e))?;
    let mut resp = agent.run(request).map_err(|e| fail(&e))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().map_err(|e| fail(&e))?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// Run a plan against `base`: PRs first, then stacks with the real numbers. Stops at the first
/// non-2xx. Returns (slice id, PR number) in creation order.
pub fn run_plan(base: &str, reqs: &[Request]) -> Result<Vec<(String, u64)>> {
    let mut made: Vec<(String, u64)> = Vec::new();
    for r in reqs {
        let mut sent = r.clone();
        substitute(&mut sent.body, &made)?;
        sent.path = substitute_path(&sent.path, &made)?;
        let (status, reply) = send(base, &sent)?;
        // GraphQL reports a failure as a 200 with `errors`
        if status >= 300 || reply.get("errors").is_some_and(|e| !e.is_null()) {
            bail!("{} {} -> {status}: {reply}", r.method, r.path);
        }
        if let (Some(id), Some(n)) = (&r.slice, reply.get("number").and_then(Value::as_u64)) {
            made.push((id.clone(), n));
        }
    }
    Ok(made)
}
