//! A blocking client for `cake serve pr --github <where>`. Two transports:
//! - `--github gh`: real GitHub through the GitHub CLI (`gh api`). After [`act_as`], gh runs with
//!   that token as its `GH_TOKEN` (in its environment only: never an argument, never printed);
//!   without it gh reads its own token from its keyring, or the caller's `GH_TOKEN`.
//! - `--github http://127.0.0.1:PORT`: plain HTTP/1.1 to a LOOPBACK fakehub; any other URL is
//!   refused before a socket is opened.

use std::io::{Read, Write};
use std::net::TcpStream;

use anyhow::{Result, bail};
use serde_json::Value;

use crate::{Request, substitute, substitute_path};

/// The `host:port` of a loopback `http://` URL, or the reason it is refused.
fn loopback_authority(base: &str) -> Result<String> {
    let Some(rest) = base.strip_prefix("http://") else {
        bail!(
            "{base}: give --github gh (real GitHub through the GitHub CLI) or http:// on loopback (a fakehub)"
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

static ACT_AS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Every later `--github gh` request of this process is sent with `token` (the first call decides;
/// a second is ignored). The token is handed to gh as `GH_TOKEN` in its environment, nowhere else.
pub fn act_as(token: &str) {
    let _ = ACT_AS.set(token.to_string());
}

/// Send one request; returns (status, JSON body, `Null` when the body is empty or not JSON).
pub fn send(base: &str, req: &Request) -> Result<(u16, Value)> {
    if base == "gh" {
        return send_gh_as(
            &std::env::var("CAKE_GH").unwrap_or_else(|_| "gh".into()),
            req,
            ACT_AS.get().map(String::as_str),
        );
    }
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

/// One request through `gh api` (`gh` is the GitHub CLI binary to run). REST: `gh api -X METHOD
/// PATH -i [--input -]`; `/graphql`: `gh api graphql -i --input -`. The status comes from the `-i`
/// status line, so a 4xx is an answer, not an error.
pub fn send_gh(gh: &str, req: &Request) -> Result<(u16, Value)> {
    send_gh_as(gh, req, None)
}

/// [`send_gh`], with `token` (when given) as gh's `GH_TOKEN`: it beats gh's keyring and the caller's
/// own `GH_TOKEN` and `GITHUB_TOKEN`, so the request is that token's account's whatever the shell holds.
pub fn send_gh_as(gh: &str, req: &Request, token: Option<&str>) -> Result<(u16, Value)> {
    use std::process::{Command, Stdio};
    let mut c = Command::new(gh);
    if let Some(t) = token {
        c.env("GH_TOKEN", t).env_remove("GITHUB_TOKEN");
    }
    c.arg("api");
    if req.path == "/graphql" {
        c.arg("graphql");
    } else {
        c.args(["-X", &req.method, req.path.trim_start_matches('/')]);
    }
    c.arg("-i");
    let body = (!req.body.is_null()).then(|| req.body.to_string());
    if body.is_some() {
        c.args(["--input", "-"]);
    }
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // ETXTBSY ("Text file busy", os error 26): a program just written is still open for writing in a
    // child that another thread forked before closing it, until that child execs. It clears in
    // moments, so spawn again a few times (as Go's os/exec does). Seen on CI: run 46813029079.
    let mut tries = 0;
    let mut child = loop {
        match c.spawn() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10 * tries));
            }
            r => break r.map_err(|e| anyhow::anyhow!("run {gh}: {e}"))?,
        }
    };
    {
        let mut i = child.stdin.take().expect("piped");
        if let Some(b) = &body {
            i.write_all(b.as_bytes())?;
        }
    }
    let o = child.wait_with_output()?;
    let text = String::from_utf8_lossy(&o.stdout).replace("\r\n", "\n");
    let Some(status) = text
        .lines()
        .next()
        .filter(|l| l.starts_with("HTTP/"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
    else {
        bail!(
            "{gh} api {}: no HTTP status: {}",
            req.path,
            String::from_utf8_lossy(&o.stderr).trim()
        );
    };
    let body = text.split_once("\n\n").map(|(_, b)| b).unwrap_or("");
    Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
}
