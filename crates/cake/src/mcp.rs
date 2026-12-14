//! `cake mcp [--shop http://127.0.0.1:PORT]`: cake's operations ([`crate::ops::OPS`]) as an MCP
//! server on stdio (JSON-RPC 2.0, one message a line). Every op is a tool:
//!
//! - an op with an `/api` route (shop, show, attention) reads it from the `cake serve ui` that
//!   `--shop` names, loopback only, so an agent here reads exactly what the page's WebMCP tool
//!   reads;
//! - every other op runs its CLI verb (this same binary), in the checkout it names, and answers
//!   with what the verb printed. GitHub is read only through cake's own readers (budgeted, and
//!   through the hub when the environment's gh config points there);
//! - a write op runs its dry run only, and answers with the line that would apply it. Nothing
//!   here applies anything: that line goes to Bobby's sign page or a land run.

use std::io::{BufRead, Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::ops::{self, Op};

/// How long one verb may run before it is stopped and the call answers that it took too long.
const VERB_LIMIT: Duration = Duration::from_secs(120);

/// The newest MCP revision this server speaks; a client asking for another gets this one.
const PROTOCOL: &str = "2025-06-18";
const KNOWN: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

pub struct Server {
    exe: String,
    /// `host:port` of the shop, checked loopback
    shop: Option<String>,
}

impl Server {
    pub fn new(exe: String, shop: Option<&str>) -> Result<Self> {
        let shop = match shop {
            None => None,
            Some(u) => {
                let hp = u
                    .strip_prefix("http://")
                    .with_context(|| format!("--shop {u}: give the shop as http://127.0.0.1:PORT"))?
                    .trim_end_matches('/');
                if hp.contains('/') {
                    bail!("--shop {u}: give the origin only, no path");
                }
                crate::ui::check_loopback(hp).with_context(|| format!("--shop {u}"))?;
                Some(hp.to_string())
            }
        };
        Ok(Server { exe, shop })
    }

    /// Serve stdin until it closes.
    pub fn run(&self) -> Result<()> {
        let stdin = std::io::stdin();
        let mut out = std::io::stdout().lock();
        for line in stdin.lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle(&line) {
                writeln!(out, "{reply}")?;
                out.flush()?;
            }
        }
        Ok(())
    }

    /// One message in, at most one reply out (a notification gets none).
    pub fn handle(&self, line: &str) -> Option<Value> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(error(Value::Null, -32700, "parse error")),
        };
        let id = msg.get("id").cloned();
        let method = msg["method"].as_str().unwrap_or("");
        let Some(id) = id else {
            return None; // notifications/initialized and the like
        };
        let r = match method {
            "initialize" => {
                let asked = msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL);
                let v = if KNOWN.contains(&asked) { asked } else { PROTOCOL };
                Ok(json!({
                    "protocolVersion": v,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "cake", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "cake's operations, the same table as the CLI, the shop's /api and its WebMCP tools. Reads read; a write (serve pr, land, stand, signed orders) is a dry run that answers with the line that would apply it, which goes to Bobby's sign page or a land run, never run from here.",
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("");
                match ops::op(name) {
                    None => Err((-32602, format!("no tool {name:?}"))),
                    Some(op) => Ok(self.call(op, &msg["params"]["arguments"])),
                }
            }
            _ => Err((-32601, format!("no method {method:?}"))),
        };
        Some(match r {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, m)) => error(id, code, &m),
        })
    }

    /// A tool call's result: the text, and whether it is an error.
    fn call(&self, op: &Op, args: &Value) -> Value {
        let input = match ops::input(op, args) {
            Ok(i) => i,
            Err(e) => return text(&e, true),
        };
        if let Some(path) = ops::api_path(op, &input.by_name) {
            return match self.shop_get(&path) {
                Ok((200, body)) => text(&body, false),
                Ok((code, body)) => text(&format!("the shop answered {code}: {body}"), true),
                Err(e) => text(&format!("{e:#}"), true),
            };
        }
        let argv = ops::run_argv(op, &input.argv);
        let (code, stdout, stderr) = match self.run_verb(&argv, input.dir.as_deref()) {
            Ok(r) => r,
            Err(e) => return text(&format!("{e:#}"), true),
        };
        let mut t = stdout;
        if !stderr.trim().is_empty() {
            t.push_str(&format!("\n[stderr]\n{}", stderr.trim_end()));
        }
        if code != 0 {
            t.push_str(&format!("\n[exit {code}]"));
        }
        if let Some(line) = ops::apply_line(op, &input.argv, input.dir.as_deref()) {
            t.push_str(&format!(
                "\n[dry run: nothing was changed. To apply, Bobby's sign page or a land run sends:]\n{line}"
            ));
        }
        text(&t, !op.ok_exit.contains(&code))
    }

    /// GET `path` from the shop: its status and body.
    fn shop_get(&self, path: &str) -> Result<(u16, String)> {
        let Some(hp) = &self.shop else {
            bail!("this tool reads the shop: start cake mcp with --shop http://127.0.0.1:PORT (the port `cake serve ui` listens on)");
        };
        let mut s = std::net::TcpStream::connect(hp).with_context(|| format!("the shop at {hp}"))?;
        s.set_read_timeout(Some(VERB_LIMIT))?;
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        )?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw)?;
        let raw = String::from_utf8_lossy(&raw);
        let (head, body) = raw.split_once("\r\n\r\n").context("the shop's reply has no body")?;
        let code = head
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .context("the shop's reply has no status")?;
        Ok((code, body.to_string()))
    }

    /// Run `cake <argv>` in `dir`: its exit status, stdout and stderr, stopped after VERB_LIMIT.
    fn run_verb(&self, argv: &[String], dir: Option<&str>) -> Result<(i32, String, String)> {
        let mut c = std::process::Command::new(&self.exe);
        c.args(argv)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(d) = dir {
            if !std::path::Path::new(d).is_dir() {
                bail!("{d} is not a directory");
            }
            c.current_dir(d);
        }
        let child = c.spawn().with_context(|| format!("running {}", self.exe))?;
        let pid = child.id();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        match rx.recv_timeout(VERB_LIMIT) {
            Ok(o) => {
                let o = o?;
                Ok((
                    o.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&o.stdout).into_owned(),
                    String::from_utf8_lossy(&o.stderr).into_owned(),
                ))
            }
            Err(_) => {
                // SAFETY: kill(2) on the child's own pid; it is still ours until it is waited on
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                bail!("cake {} ran past {}s and was stopped", argv.join(" "), VERB_LIMIT.as_secs())
            }
        }
    }
}

/// `tools/list`: every op.
pub fn tools() -> Vec<Value> {
    ops::OPS
        .iter()
        .map(|o| {
            json!({
                "name": o.name,
                "title": o.title,
                "description": o.description(),
                "inputSchema": o.input_schema(),
                // a write is offered as its dry run only, so every tool here is read-only
                "annotations": {
                    "title": o.title,
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": true,
                },
            })
        })
        .collect()
}

fn text(t: &str, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": t}], "isError": is_error})
}

fn error(id: Value, code: i64, m: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": m}})
}
