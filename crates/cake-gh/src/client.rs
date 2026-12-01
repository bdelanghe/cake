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
    let direct = (!spec.is_empty() && !is_api(spec)).then_some(spec);
    cake_forge::proxy::resolve_root("GitHub API", API_ENV, direct, flag, env)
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
    cake_forge::proxy::check_root(root)?;
    let url = if req.path == "/graphql" {
        graphql_url(root)
    } else {
        format!(
            "{}/{}",
            root.trim_end_matches('/'),
            req.path.trim_start_matches('/')
        )
    };
    cake_forge::proxy::send(
        &url,
        &req.method,
        &format!("{} {}", req.method, req.path),
        &[
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
        &req.body,
    )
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
