//! How a forge reaches its API: cake holds no credential and sets no `Authorization` header, so a
//! forge talks, in its own API shape, to a proxy that holds the credential and adds it. This is
//! the shared part: where the proxy is, and one unauthenticated request to it.

use anyhow::{Result, bail};
use serde_json::Value;

/// The proxy's root URL. A `direct` URL (what `--github` or `--gitlab` was given) is used as is;
/// otherwise `flag` (`--github-api`), else the environment variable `env_var`. With none of them
/// it is an error naming `env_var`: there is no default that reaches a forge directly.
pub fn resolve_root(
    what: &str,
    env_var: &str,
    direct: Option<&str>,
    flag: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    let url = match direct.filter(|d| !d.is_empty()) {
        Some(d) => d.to_string(),
        None => match flag
            .map(str::to_string)
            .or_else(|| env(env_var))
            .filter(|u| !u.is_empty())
        {
            Some(u) => u,
            None => bail!(
                "no {what} URL: cake holds no credential and talks to a proxy that does; set {env_var} (or pass the flag) to the proxy's address"
            ),
        },
    };
    check_root(&url)?;
    Ok(url.trim_end_matches('/').to_string())
}

/// `https://` anywhere; plain `http://` only on loopback.
pub fn check_root(url: &str) -> Result<()> {
    if url.starts_with("https://") {
        return Ok(());
    }
    let Some(rest) = url.strip_prefix("http://") else {
        bail!("{url}: give https://HOST, or http:// on loopback");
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

/// One unauthenticated request to `url`; returns (status, JSON body, `Null` when the body is empty
/// or not JSON). A 4xx or 5xx is an answer, not an error. Redirects are followed. `what` names the
/// request in an error.
pub fn send(
    url: &str,
    method: &str,
    what: &str,
    headers: &[(&str, &str)],
    body: &Value,
) -> Result<(u16, Value)> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .user_agent("cake")
        .build()
        .into();
    let mut b = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let payload = if body.is_null() {
        Vec::new()
    } else {
        b = b.header("Content-Type", "application/json");
        body.to_string().into_bytes()
    };
    let fail = |e: &dyn std::fmt::Display| anyhow::anyhow!("{what}: {e}");
    let request = b.body(payload).map_err(|e| fail(&e))?;
    let mut resp = agent.run(request).map_err(|e| fail(&e))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().map_err(|e| fail(&e))?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}
