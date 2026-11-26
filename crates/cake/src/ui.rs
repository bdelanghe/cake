//! `cake serve ui`: a read-mostly HTTP server so a plan can be read, and commented on with the
//! Clax extension, in a browser (tailnet, Caddy). GET only: there are no write endpoints, writes
//! stay cake verbs behind signing. It makes no GitHub calls: drift is computed against the last
//! snapshot of what GitHub holds, `github.pulls.json` (GET .../pulls?state=open) and
//! `github.stacks.json` (GET .../stacks) beside each plan, as `cake fetch --out --stacks` writes
//! them: exactly the files `serve pr --update --open/--stacks` reads.
//!
//! Pages: `/` targets; `/t/N` its stacks and slices; `/t/N/s/ID` one slice (hunks, the derived PR
//! body as `serve pr` would send it, drift); `/t/N/fridge`; `/t/N/pins`.
//! Every page follows the Clax page contract: a `<title>`, CSS tokens on `:root` with a dark mode,
//! an explicit body background, phone width.
//!
//! Each page is built by running the cake verbs themselves in the wip's clone (`show`, `serve pr
//! --dry-run`), so the UI can never disagree with them.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use cake_core::{cut::Cut, pins::Pins};
use serde_json::Value;

use crate::watch::{Targets, Wip};

pub struct Ui {
    pub cake: String,
    pub targets: Targets,
    /// Host header values (lowercased, without port) accepted besides loopback names.
    pub allow_hosts: Vec<String>,
    /// Slice pages by (target, slice) and a digest of everything they are made from.
    cache: Mutex<HashMap<(usize, String), (String, String)>>,
    active: AtomicUsize,
}

/// Where a cached page gets its wip commit and snapshot age put in (those age without the page changing).
const PROVENANCE: &str = "<!--provenance-->";
const MAX_CONNECTIONS: usize = 16;
const MAX_REQUEST_BYTES: u64 = 8192;

/// A `--listen` address must be loopback: the pages are a read of the plans, never for the network.
pub fn check_loopback(addr: &str) -> Result<()> {
    use std::net::ToSocketAddrs;
    let mut any = false;
    for a in addr
        .to_socket_addrs()
        .with_context(|| format!("--listen {addr}"))?
    {
        any = true;
        if !a.ip().is_loopback() {
            bail!("--listen {addr}: not a loopback address; reach it through Caddy or tailscale serve");
        }
    }
    if !any {
        bail!("--listen {addr}: resolves to nothing");
    }
    Ok(())
}

/// Whether a Host header names this machine itself (DNS rebinding sends another name).
fn host_ok(host: &str, allow: &[String]) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let name = match h.strip_prefix('[') {
        Some(rest) => format!("[{}", rest.split(']').next().unwrap_or("")) + "]",
        None => h.split(':').next().unwrap_or("").to_string(),
    };
    name == "localhost"
        || name.ends_with(".localhost")
        || name == "127.0.0.1"
        || name == "[::1]"
        || allow.iter().any(|a| *a == name)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const CSS: &str = ":root{--bg:#fafaf7;--fg:#1d1d1b;--muted:#666;--line:#d8d8d0;--card:#fff;--accent:#0b5cad;--bad:#b3261e;--ok:#1b7a3a}\
@media (prefers-color-scheme:dark){:root{--bg:#161616;--fg:#e8e8e3;--muted:#9a9a94;--line:#333;--card:#1f1f1f;--accent:#7ab7ff;--bad:#ff8a80;--ok:#7fd99a}}\
html{background:var(--bg)}body{background:var(--bg);color:var(--fg);font:16px/1.45 system-ui,sans-serif;margin:0 auto;padding:12px;max-width:44rem}\
a{color:var(--accent)}pre{background:var(--card);border:1px solid var(--line);padding:8px;overflow-x:auto;white-space:pre-wrap;word-break:break-word}\
.card{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:8px 12px;margin:8px 0}\
.muted{color:var(--muted)}.bad{color:var(--bad)}.ok{color:var(--ok)}code{word-break:break-all}nav{margin-bottom:8px}\
.mark{height:1.2em;width:auto;vertical-align:-.2em}";

/// The brand images the pages use (assets/, cut from the sticker sheet), served from the binary:
/// the favicon and the status marks (lock = pinned, check = iced, snowflake = fridge).
const ASSETS: &[(&str, &[u8])] = &[
    ("favicon-32.png", include_bytes!("../../../assets/favicon-32.png")),
    ("apple-touch-icon.png", include_bytes!("../../../assets/apple-touch-icon.png")),
    ("mark-pinned.png", include_bytes!("../../../assets/mark-pinned.png")),
    ("mark-iced.png", include_bytes!("../../../assets/mark-iced.png")),
    ("mark-fridge.png", include_bytes!("../../../assets/mark-fridge.png")),
];

/// The bytes at `path` (`/assets/<name>`, or the `/favicon.ico` browsers ask for unprompted).
fn asset(path: &str) -> Option<&'static [u8]> {
    let name = match path {
        "/favicon.ico" => "favicon-32.png",
        p => p.strip_prefix("/assets/")?,
    };
    ASSETS.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

/// A status mark with its own alt text (a screen reader says what the picture is; the word beside
/// it says what it means).
fn mark(file: &str, alt: &str) -> String {
    format!("<img class=\"mark\" src=\"/assets/{file}\" alt=\"{alt}\">")
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><link rel=\"icon\" type=\"image/png\" href=\"/assets/favicon-32.png\"><link rel=\"apple-touch-icon\" href=\"/assets/apple-touch-icon.png\"><title>{}</title><style>{CSS}</style></head><body><nav><a href=\"/\">cake</a></nav><h1>{}</h1>{body}</body></html>",
        esc(title),
        esc(title)
    )
}

fn age(secs: u64) -> String {
    match secs {
        0..=119 => format!("{secs}s"),
        120..=7199 => format!("{}m", secs / 60),
        7200..=172799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// A digest of parts, each length-prefixed so no two lists of parts collide.
fn digest(parts: &[String]) -> String {
    let mut s = String::new();
    for p in parts {
        s += &format!("{}:{p}", p.len());
    }
    cake_core::pins::sha256(&s)
}

impl Ui {
    fn wip(&self, i: usize) -> Result<&Wip> {
        self.targets
            .wips
            .get(i)
            .with_context(|| format!("no target {i}"))
    }

    /// The wip's rev in its clone, read locally (no fetch): the local <branch> first (it is what
    /// the plan in `dir`, a working tree, was cut against), else origin/<branch>. Never `HEAD`:
    /// as the sha of the commit, so the pages and the cache say exactly which one.
    fn rev(&self, w: &Wip) -> Result<String> {
        for cand in [w.branch.clone(), format!("origin/{}", w.branch)] {
            let o = Command::new("git")
                .current_dir(&w.clone)
                .args(["rev-parse", "-q", "--verify", &format!("{cand}^{{commit}}")])
                .output()?;
            if o.status.success() {
                return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string());
            }
        }
        bail!("{}: neither {0} nor origin/{0} exists in {}", w.branch, w.clone.display())
    }

    /// One line saying what a page is a view of: the wip commit and the snapshot's age.
    fn provenance(&self, w: &Wip) -> String {
        let sha = self.rev(w).unwrap_or_default();
        let snap = match self.snapshot(w).and_then(|(p, _)| std::fs::metadata(p).ok()) {
            Some(m) => match m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()) {
                Some(a) => format!("GitHub snapshot {} old", age(a.as_secs())),
                None => "GitHub snapshot from the future".into(),
            },
            None => "no GitHub snapshot (cake fetch writes it)".into(),
        };
        format!(
            "<p class=\"muted\">wip <code>{}</code> · {}</p>",
            esc(sha.get(..12).unwrap_or("?")),
            esc(&snap)
        )
    }

    /// Run a cake verb for the wip with `--json`; its stdout as a JSON value.
    fn verb(&self, w: &Wip, verb: &[&str]) -> Result<Value> {
        let d = &w.dir;
        let s = |p: PathBuf| p.to_string_lossy().to_string();
        let mut a: Vec<String> = verb.iter().map(|x| x.to_string()).collect();
        a.extend([
            "--json".into(),
            "--repo".into(),
            s(w.clone.clone()),
            "--wip".into(),
            self.rev(w)?,
            "--plan".into(),
            s(d.join("plan.toml")),
            "--lock".into(),
            s(d.join("cake.lock")),
            "--pins".into(),
            s(d.join("cake.pins")),
        ]);
        let o = Command::new(&self.cake).args(&a).output()?;
        let out = String::from_utf8_lossy(&o.stdout);
        match serde_json::from_str(out.trim()) {
            Ok(v) => Ok(v),
            Err(_) => bail!(
                "cake {}: {}",
                verb.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            ),
        }
    }

    /// What `cake fetch --out github.pulls.json --stacks github.stacks.json` wrote beside the plan.
    fn snapshot(&self, w: &Wip) -> Option<(PathBuf, Option<PathBuf>)> {
        let (pulls, stacks) = (w.dir.join("github.pulls.json"), w.dir.join("github.stacks.json"));
        pulls
            .is_file()
            .then(|| (pulls, stacks.is_file().then_some(stacks)))
    }

    /// `serve pr --dry-run`: the derived bodies and, with a snapshot, the drift.
    fn served(&self, w: &Wip) -> Result<(Value, bool)> {
        let snap = self.snapshot(w);
        let mut v = vec!["serve", "pr", "--github-repo", &w.repo, "--dry-run"];
        let (p, s);
        if let Some((pulls, stacks)) = &snap {
            p = pulls.to_string_lossy().to_string();
            v.extend(["--update", "--open", &p]);
            if let Some(st) = stacks {
                s = st.to_string_lossy().to_string();
                v.extend(["--stacks", &s]);
            }
        }
        Ok((self.verb(w, &v)?, snap.is_some()))
    }

    fn cut(&self, w: &Wip) -> Result<Cut> {
        Cut::parse(&std::fs::read_to_string(w.dir.join("plan.toml"))?)
    }

    fn pins(&self, w: &Wip) -> Result<Pins> {
        Pins::load(&w.dir.join("cake.pins").to_string_lossy())
    }

    /// A page built from the verbs (seconds): kept until something it is made from changes (the
    /// wip commit, the plan, lock, pins or GitHub snapshot). The snapshot's age is not cached.
    fn cached(
        &self,
        i: usize,
        name: &str,
        build: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let rd = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
        let (pulls, stacks) = (w.dir.join("github.pulls.json"), w.dir.join("github.stacks.json"));
        let key = digest(&[
            w.repo.clone(),
            self.rev(w).unwrap_or_default(),
            rd(w.dir.join("plan.toml")),
            rd(w.dir.join("cake.lock")),
            rd(w.dir.join("cake.pins")),
            rd(pulls),
            rd(stacks),
        ]);
        let slot = (i, name.to_string());
        let hit = self
            .cache
            .lock()
            .ok()
            .and_then(|c| c.get(&slot).filter(|(k, _)| *k == key).map(|(_, h)| h.clone()));
        let html = match hit {
            Some(h) => h,
            None => {
                let Some(h) = build()? else { return Ok(None) };
                if let Ok(mut c) = self.cache.lock() {
                    c.insert(slot, (key, h.clone()));
                }
                h
            }
        };
        Ok(Some(html.replace(PROVENANCE, &self.provenance(w))))
    }

    fn route(&self, path: &str) -> Result<Option<String>> {
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        Ok(match parts.as_slice() {
            [""] => Some(self.index()),
            ["t", n] => {
                let i = self.idx(n)?;
                self.cached(i, "", || Ok(Some(self.target(i)?)))?
            }
            ["t", n, "s", id] => {
                let i = self.idx(n)?;
                self.cached(i, &format!("s/{id}"), || self.slice(i, id))?
            }
            ["t", n, "fridge"] => Some(self.fridge(self.idx(n)?)?),
            ["t", n, "pins"] => Some(self.pins_page(self.idx(n)?)?),
            _ => None,
        })
    }

    fn idx(&self, n: &str) -> Result<usize> {
        let i: usize = n.parse().context("target number")?;
        self.wip(i)?;
        Ok(i)
    }

    fn index(&self) -> String {
        let mut b = String::new();
        for (i, w) in self.targets.wips.iter().enumerate() {
            b += &format!(
                "<div class=\"card\"><a href=\"/t/{i}\">{}</a> <span class=\"muted\">{}</span></div>",
                esc(&w.repo),
                esc(&w.branch)
            );
        }
        if b.is_empty() {
            b = "<p class=\"muted\">no targets</p>".into();
        }
        page("cake targets", &b)
    }

    fn target(&self, i: usize) -> Result<String> {
        let w = self.wip(i)?;
        let cut = self.cut(w)?;
        let pins = self.pins(w)?;
        let shown = self.verb(w, &["show"]);
        let mut b = format!(
            "<p class=\"muted\">{} · {}</p>{PROVENANCE}<p><a href=\"/t/{i}/fridge\">{} fridge</a> · <a href=\"/t/{i}/pins\">pins</a></p>",
            esc(&w.repo),
            esc(&w.branch),
            mark("mark-fridge.png", "snowflake icon")
        );
        b += &match &shown {
            Ok(v) if v["iced"] == true => {
                format!("<p class=\"ok\">{} iced</p>", mark("mark-iced.png", "check mark icon"))
            }
            Ok(v) => format!(
                "<p class=\"bad\">not iced: {}</p>",
                esc(&v["reasons"].to_string())
            ),
            Err(e) => format!("<p class=\"bad\">{}</p>", esc(&format!("{e:#}"))),
        };
        // stacks: each chain bottom first; a slice that stands on the trunk starts one
        let parents = cut.parents();
        let m = cut.slices.len();
        for (top, _) in cut.slices.iter().enumerate() {
            if parents.iter().any(|p| *p == Some(top)) {
                continue; // not a top of a chain
            }
            let chain = cut.chain_of(top);
            b += "<div class=\"card\"><b>stack</b><ol>";
            for s in chain {
                let sl = &cut.slices[s];
                let pinned = if pins.get(&sl.id).is_some() {
                    format!(
                        " <span class=\"ok\">{} pinned</span>",
                        mark("mark-pinned.png", "lock icon")
                    )
                } else {
                    String::new()
                };
                b += &format!(
                    "<li><a href=\"/t/{i}/s/{}\">{}/{m} {}</a>{pinned}</li>",
                    esc(&sl.id),
                    s + 1,
                    esc(sl.outcome.as_deref().unwrap_or(&sl.title))
                );
            }
            b += "</ol></div>";
        }
        // drift summary
        match self.served(w) {
            Ok((v, true)) => {
                let d = v["differences"].as_array().cloned().unwrap_or_default();
                if d.is_empty() {
                    b += "<p class=\"ok\">no drift from the GitHub snapshot</p>";
                } else {
                    b += &format!(
                        "<p class=\"bad\">{} difference(s) from the GitHub snapshot</p><pre>{}</pre>",
                        d.len(),
                        esc(&serde_json::to_string_pretty(&d)?)
                    );
                }
            }
            Ok((_, false)) => b += "<p class=\"muted\">no GitHub snapshot: drift unknown</p>",
            Err(e) => b += &format!("<p class=\"bad\">{}</p>", esc(&format!("{e:#}"))),
        }
        Ok(page(&format!("{} {}", w.repo, w.branch), &b))
    }

    fn slice(&self, i: usize, id: &str) -> Result<Option<String>> {
        let w = self.wip(i)?;
        let cut = self.cut(w)?;
        let Some(pos) = cut.slices.iter().position(|s| s.id == id) else {
            return Ok(None);
        };
        let sl = &cut.slices[pos];
        let pins = self.pins(w)?;
        let mut b = format!(
            "<p class=\"muted\"><a href=\"/t/{i}\">{}</a> · slice {}/{} · {}</p>",
            esc(&w.branch),
            pos + 1,
            cut.slices.len(),
            if pins.get(id).is_some() { "pinned" } else { "planning" }
        ) + PROVENANCE;
        // hunks
        b += "<h2>hunks</h2>";
        match self.verb(w, &["show"]) {
            Ok(v) => {
                let owner = v["owners"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|o| o["owner"] == id);
                b += "<div class=\"card\">";
                for h in owner
                    .and_then(|o| o["hunks"].as_array())
                    .into_iter()
                    .flatten()
                {
                    b += &format!(
                        "<div><code>{}#{}</code></div>",
                        esc(h["path"].as_str().unwrap_or("")),
                        esc(h["id"].as_str().unwrap_or(""))
                    );
                }
                b += "</div>";
            }
            Err(e) => b += &format!("<p class=\"bad\">{}</p>", esc(&format!("{e:#}"))),
        }
        // derived body and drift
        match self.served(w) {
            Ok((v, snap)) => {
                let want = v["bodies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|x| x["slice"] == id);
                b += "<h2>derived PR</h2>";
                if let Some(x) = want {
                    b += &format!(
                        "<p><b>{}</b></p><pre>{}</pre>",
                        esc(x["title"].as_str().unwrap_or("")),
                        esc(x["body"].as_str().unwrap_or(""))
                    );
                }
                b += "<h2>drift</h2>";
                if !snap {
                    b += "<p class=\"muted\">no GitHub snapshot: drift unknown</p>";
                } else {
                    let d: Vec<&Value> = v["differences"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|d| d["slice"] == id)
                        .collect();
                    if d.is_empty() {
                        b += "<p class=\"ok\">matches the GitHub snapshot</p>";
                    } else {
                        for x in d {
                            b += &format!(
                                "<pre>{}</pre>",
                                esc(&serde_json::to_string_pretty(x)?)
                            );
                        }
                    }
                }
            }
            Err(e) => b += &format!("<p class=\"bad\">{}</p>", esc(&format!("{e:#}"))),
        }
        Ok(Some(page(&format!("{id}: {}", sl.title), &b)))
    }

    fn fridge(&self, i: usize) -> Result<String> {
        let w = self.wip(i)?;
        let cut = self.cut(w)?;
        let mut b = format!(
            "<p>why: {}</p>",
            esc(cut.fridge.why.as_deref().unwrap_or("(none given)"))
        );
        b += "<div class=\"card\">";
        for t in &cut.fridge.take {
            b += &format!("<div><code>{}</code></div>", esc(t));
        }
        b += "</div>";
        if let Some(s) = &cut.fridge.since {
            b += &format!("<p class=\"muted\">since {}</p>", esc(s));
        }
        Ok(page(&format!("fridge: {}", w.branch), &b))
    }

    fn pins_page(&self, i: usize) -> Result<String> {
        let w = self.wip(i)?;
        let pins = self.pins(w)?;
        let mut b = String::new();
        for p in &pins.pins {
            b += &format!(
                "<div class=\"card\"><a href=\"/t/{i}/s/{}\">{}</a><br><span class=\"muted\">tree <code>{}</code><br>body sha256 <code>{}</code></span></div>",
                esc(&p.slice),
                esc(&p.slice),
                esc(&p.tree),
                esc(&p.body_sha256)
            );
        }
        if b.is_empty() {
            b = "<p class=\"muted\">nothing is pinned</p>".into();
        }
        Ok(page(&format!("pins: {}", w.branch), &b))
    }

    /// The request line and the Host header, read within MAX_REQUEST_BYTES; `Err(status)` for a
    /// request that is too long or has no end to its head.
    fn read_head(s: &TcpStream) -> Result<(String, String), &'static str> {
        let mut r = BufReader::new(s.take(MAX_REQUEST_BYTES));
        let mut line = String::new();
        let n = r.read_line(&mut line).map_err(|_| "400 Bad Request")?;
        if n == 0 || !line.ends_with('\n') {
            return Err(if n as u64 >= MAX_REQUEST_BYTES {
                "414 URI Too Long"
            } else {
                "400 Bad Request"
            });
        }
        let mut host = String::new();
        loop {
            let mut h = String::new();
            let n = r.read_line(&mut h).map_err(|_| "400 Bad Request")?;
            if n == 0 || !h.ends_with('\n') {
                return Err("431 Request Header Fields Too Large");
            }
            if h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.trim().eq_ignore_ascii_case("host") {
                    host = v.trim().to_string();
                }
            }
        }
        Ok((line, host))
    }

    fn handle(&self, mut s: TcpStream) -> Result<()> {
        let refuse = |s: &mut TcpStream, status: &str| -> Result<()> {
            let body = page(status, "<p>refused</p>");
            write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            drain(s);
            Ok(())
        };
        let (line, host) = match Self::read_head(&s) {
            Ok(x) => x,
            Err(status) => return refuse(&mut s, status),
        };
        let mut it = line.split_whitespace();
        let (method, target) = (it.next().unwrap_or(""), it.next().unwrap_or("/"));
        let path = target.split(['?', '#']).next().unwrap_or("/");
        // DNS rebinding: a page on another name that resolves to 127.0.0.1 sends its own Host
        if !host_ok(&host, &self.allow_hosts) {
            return refuse(&mut s, "403 Forbidden");
        }
        // the brand images: bytes from the binary, GET and HEAD like everything else here
        if (method == "GET" || method == "HEAD")
            && let Some(png) = asset(path)
        {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nCache-Control: public, max-age=86400\r\nConnection: close\r\nAllow: GET, HEAD\r\n\r\n",
                png.len()
            );
            s.write_all(head.as_bytes())?;
            if method != "HEAD" {
                s.write_all(png)?;
            }
            drain(&mut s);
            return Ok(());
        }
        let (status, body) = if method != "GET" && method != "HEAD" {
            ("405 Method Not Allowed", page("405", "<p>read-only: GET only</p>"))
        } else {
            match self.route(path) {
                Ok(Some(b)) => ("200 OK", b),
                Ok(None) => ("404 Not Found", page("404", "<p>not found</p>")),
                Err(e) => (
                    "500 Internal Server Error",
                    page("error", &format!("<pre>{}</pre>", esc(&format!("{e:#}")))),
                ),
            }
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nAllow: GET, HEAD\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes())?;
        if method != "HEAD" {
            s.write_all(body.as_bytes())?;
        }
        drain(&mut s);
        Ok(())
    }

    /// One thread per connection (a slow page must not hold the others), at most MAX_CONNECTIONS
    /// at once; past that a connection is answered 503 on the spot.
    pub fn serve(self: Arc<Self>, l: TcpListener) -> Result<()> {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let _ = c.set_write_timeout(Some(std::time::Duration::from_secs(5)));
            if self.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                self.active.fetch_sub(1, Ordering::SeqCst);
                let _ = c.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let me = Arc::clone(&self);
            std::thread::spawn(move || {
                // a client that went away mid-reply is not worth a log line
                if let Err(e) = me.handle(c) {
                    let gone = e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                        )
                    });
                    if !gone {
                        eprintln!("cake serve ui: {e:#}");
                    }
                }
                me.active.fetch_sub(1, Ordering::SeqCst);
            });
        }
        Ok(())
    }

    pub fn new(cake: String, targets: Targets, allow_hosts: Vec<String>) -> Ui {
        Ui {
            cake,
            targets,
            allow_hosts: allow_hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect(),
            cache: Mutex::new(HashMap::new()),
            active: AtomicUsize::new(0),
        }
    }
}

/// End a reply without losing it: closing a socket with unread request bytes in its buffer makes
/// the kernel send a reset, and a reset discards the reply the client has not read yet (macOS and
/// Linux differ on when). So send our FIN first, then read and drop what the client still sends
/// (bounded in bytes and time) until it closes.
fn drain(s: &mut TcpStream) {
    let _ = s.flush();
    let _ = s.shutdown(std::net::Shutdown::Write);
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut left: u64 = 4 << 20;
    let mut buf = [0u8; 8192];
    while left > 0 {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n as u64),
        }
    }
}

pub fn load_targets(path: &Path) -> Result<Targets> {
    Ok(toml::from_str(&std::fs::read_to_string(path)?)?)
}
