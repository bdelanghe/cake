//! A blocking client for `cake serve pr --github <url>`. It speaks plain HTTP/1.1 to LOOPBACK ONLY
//! (fakehub); anything else is refused before a socket is opened. The real GitHub client (TLS, a
//! token) is deliberately not here. No credential is ever read or sent.

use std::io::{Read, Write};
use std::net::TcpStream;

use anyhow::{Result, bail};
use serde_json::Value;

use crate::{Request, substitute, substitute_path};

/// The `host:port` of a loopback `http://` URL, or the reason it is refused.
fn loopback_authority(base: &str) -> Result<String> {
    let Some(rest) = base.strip_prefix("http://") else {
        bail!(
            "{base}: only http:// on loopback is supported (the real GitHub client is not built)"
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
        if status >= 300 {
            bail!("{} {} -> {status}: {reply}", r.method, r.path);
        }
        if let (Some(id), Some(n)) = (&r.slice, reply.get("number").and_then(Value::as_u64)) {
            made.push((id.clone(), n));
        }
    }
    Ok(made)
}
