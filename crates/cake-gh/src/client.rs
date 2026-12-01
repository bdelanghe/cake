//! A blocking client for `cake serve pr --github <where>`. Two transports:
//! - `--github api` (`gh` is the older spelling of the same thing): the GitHub REST/GraphQL API
//!   over HTTPS, straight from Rust (no `gh` process). The token comes only from the environment
//!   (`GH_TOKEN`, then `GITHUB_TOKEN`); it is never read from disk, never printed and redacted from
//!   every error.
//! - `--github http://127.0.0.1:PORT`: plain HTTP/1.1 to a LOOPBACK fakehub; any other URL is
//!   refused before a socket is opened. No token is sent there.
//!
//! `CAKE_GITHUB_API=http://127.0.0.1:PORT` points the `api` transport at a loopback server (the
//! tests' stand-in for GitHub); like any loopback target it gets no token.

use std::io::{Read, Write};
use std::net::TcpStream;

use anyhow::{Result, bail};
use serde_json::Value;

use crate::{Request, substitute, substitute_path};

/// The `host:port` of a loopback `http://` URL, or the reason it is refused.
fn loopback_authority(base: &str) -> Result<String> {
    let Some(rest) = base.strip_prefix("http://") else {
        bail!(
            "{base}: give --github api (real GitHub over HTTPS) or http:// on loopback (a fakehub)"
        );
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
    let ok_host = matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    if !ok_host || port.parse::<u16>().is_err() {
        bail!(
            "{base}: only a loopback address with a port (127.0.0.1:N, localhost:N) is supported"
        );
    }
    Ok(if host == "localhost" {
        format!("127.0.0.1:{port}")
    } else {
        authority.to_string()
    })
}

/// Send one request; returns (status, JSON body, `Null` when the body is empty or not JSON).
pub fn send(base: &str, req: &Request) -> Result<(u16, Value)> {
    if is_api(base) {
        return match std::env::var("CAKE_GITHUB_API") {
            Ok(over) if !over.is_empty() => send_loopback(&over, req),
            _ => send_api(req),
        };
    }
    send_loopback(base, req)
}

/// `--github api`, or `gh`, its older spelling.
pub fn is_api(base: &str) -> bool {
    matches!(base, "api" | "gh")
}

fn send_loopback(base: &str, req: &Request) -> Result<(u16, Value)> {
    let addr = loopback_authority(base)?;
    let payload = if req.body.is_null() {
        String::new()
    } else {
        req.body.to_string()
    };
    let head = format!(
        "{} {} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        req.method,
        req.path,
        payload.len()
    );
    let mut s = TcpStream::connect(&addr)?;
    s.write_all(head.as_bytes())?;
    s.write_all(payload.as_bytes())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("no HTTP status in the reply"))?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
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


const API_ROOT: &str = "https://api.github.com";
const API_VERSION: &str = "2022-11-28";

/// The token: `GH_TOKEN`, then `GITHUB_TOKEN`, from the environment only.
pub fn token_from(get: impl Fn(&str) -> Option<String>) -> Result<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .filter_map(|k| get(k))
        .map(|t| t.trim().to_string())
        .find(|t| !t.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no GitHub token: set GH_TOKEN (or GITHUB_TOKEN) in the environment; cake reads no other source"
            )
        })
}

/// One request to real GitHub over HTTPS, authenticated by the environment's token.
pub fn send_api(req: &Request) -> Result<(u16, Value)> {
    let token = token_from(|k| std::env::var(k).ok())?;
    send_with_token(API_ROOT, &token, req)
}

/// One request to `root` (an `https://` API root; `http://` only in tests, on loopback) with
/// `Authorization: Bearer <token>`. REST goes to `root/PATH`, GraphQL to `root/graphql`, as
/// `gh api` addressed them. The status is an answer, not an error: a 4xx returns `(status, body)`
/// (`Null` when the body is empty or not JSON). Redirects are followed; ureq drops the
/// Authorization header when one leaves the host. The token is redacted from every error.
pub fn send_with_token(root: &str, token: &str, req: &Request) -> Result<(u16, Value)> {
    let fail = |e: &dyn std::fmt::Display| {
        anyhow::anyhow!("{}", format!("{} {}: {e}", req.method, req.path).replace(token, "***"))
    };
    let url = format!(
        "{}/{}",
        root.trim_end_matches('/'),
        req.path.trim_start_matches('/')
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .user_agent("cake")
        .build()
        .into();
    let mut b = ureq::http::Request::builder()
        .method(req.method.as_str())
        .uri(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION);
    let body = if req.body.is_null() {
        Vec::new()
    } else {
        b = b.header("Content-Type", "application/json");
        req.body.to_string().into_bytes()
    };
    let request = b.body(body).map_err(|e| fail(&e))?;
    let mut resp = agent.run(request).map_err(|e| fail(&e))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().map_err(|e| fail(&e))?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}
