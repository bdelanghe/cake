//! `cake serve ui`: a read-mostly HTTP server so a plan can be read, and commented on with the
//! Clax extension, in a browser (tailnet, Caddy). GET only: there are no write endpoints, writes
//! stay cake verbs behind signing.
//!
//! Pages: `/` cake shop, a shop window over every configured target plus every other repo of its
//! owner that has the wip branch (`cake shop`), and how cake works; `/t/N` one target's stack and
//! its drift from GitHub; `/t/N/s/ID` one slice (hunks, the derived PR body as `serve pr` would
//! send it, drift); `/t/N/fridge`; `/t/N/pins`.
//! Every page follows the Clax page contract: a `<title>`, CSS tokens on `:root` with a dark mode,
//! an explicit body background, phone width.
//!
//! Each target page is built by running the cake verbs themselves in the wip's clone (`show`,
//! `serve pr --dry-run`), so the UI can never disagree with them. It makes no GitHub calls of its
//! own, for any page, the shop window included: drift is read from the last snapshot of what
//! GitHub holds, `<plan dir>/github.pulls.json` (GET .../pulls?state=open) and `.stacks.json`
//! (GET .../stacks), exactly the files `serve pr --update --open/--stacks` read; the shop window
//! is read from `<targets dir>/shop-<owner>.json`, exactly what `cake shop --owner <owner> --out
//! shop-<owner>.json` writes (a cron or `cake watch`-style job runs it; this page never does). An
//! owner with no such file, or one `cake shop` could not fully write, says so in words and still
//! shows that owner's configured targets.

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
    /// The targets file's own directory: where `shop-<owner>.json` is looked for. `None` when the
    /// targets file has no parent to speak of (it was given as a bare filename).
    pub shop_dir: Option<PathBuf>,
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

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// What a page says when a cake command fails for a target: one plain sentence naming the part that is
/// missing and, where the cause is one a person can act on, that cause. The command's own output (a git
/// error, a path, a stack of contexts) is never put on the page: it goes to this server's stderr, the
/// service's log, for whoever keeps it.
fn plain_error(what: &str, e: &dyn std::fmt::Display) -> String {
    let text = format!("{e:#}");
    eprintln!("{what}: {text}");
    let why = if text.contains("bad object") || text.contains("unknown revision") {
        // a commit the clone has not fetched, or a base the plan misnames: both read the same from here
        "the plan names a commit or branch this target's clone does not have"
    } else if text.contains("No such file or directory") {
        "a file, directory or program this target needs is not where it is expected"
    } else {
        "cake could not read this target"
    };
    format!(
        "<p class=\"bad\">{} cannot be shown right now: {why}.</p>",
        esc(what)
    )
}

/// Where Changeling serves GitHub's paths (`github.com/o/r/...` is `<this>/o/r/...`).
const CHANGELING_GH: &str = "https://changeling.tail556f5b.ts.net/gh";

/// A ref as a URL path: its slashes stay (Changeling and GitHub read `wip/x` as written), every
/// byte outside the unreserved set is percent-encoded.
fn ref_path(r: &str) -> String {
    r.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A link to the diff of `branch` in Changeling: against `base` when one is known, else against
/// the repository's default branch (Changeling's compare with the base left out). `repo` is
/// `owner/name`. The link text names the repository, so a list of them reads apart.
fn changeling_diff(repo: &str, base: Option<&str>, branch: &str) -> String {
    let spec = match base {
        Some(b) => format!("{}...{}", ref_path(b), ref_path(branch)),
        None => ref_path(branch),
    };
    format!(
        "<a href=\"{CHANGELING_GH}/{}/compare/{spec}\">{} {} diff in Changeling</a>",
        ref_path(repo),
        esc(repo),
        esc(branch)
    )
}

/// Who a [`cake_gh::Difference`] (carried here as `Value`, `field`/`pr`/`slice`/`github`/`cake`)
/// is about, in words.
fn diff_who(d: &Value) -> String {
    match (d["slice"].as_str(), d["pr"].as_u64()) {
        (Some(s), Some(n)) => format!("slice {s} (PR #{n})"),
        (Some(s), None) => format!("slice {s}"),
        (None, Some(n)) => format!("PR #{n}"),
        (None, None) => "the stack".into(),
    }
}

/// One side of a difference, in words: never the raw JSON value.
fn diff_word(v: &Value) -> String {
    match v {
        Value::String(s) if s.is_empty() => "nothing".into(),
        Value::String(s) => s.clone(),
        Value::Null => "nothing".into(),
        Value::Bool(b) => b.to_string(),
        v => v.to_string(),
    }
}

/// One sentence for the target page's summary: long bodies are named by their length, never
/// dumped (`body text differs (123 character(s) vs 90)`), everything else states both sides.
fn diff_sentence(d: &Value) -> String {
    let who = diff_who(d);
    let field = d["field"].as_str().unwrap_or("?");
    if field == "body" {
        return match (d["cake"].as_str(), d["github"].as_str()) {
            (Some(c), Some(g)) => format!(
                "{who}: body text differs ({} character(s) vs {}).",
                c.chars().count(),
                g.chars().count()
            ),
            _ => format!("{who}: body text differs."),
        };
    }
    format!("{who}: {field} — cake has {}, GitHub has {}.", diff_word(&d["cake"]), diff_word(&d["github"]))
}

/// The same difference, in full, for the slice page: a `body` difference shows both whole texts
/// (never truncated here — the target page already named their lengths), anything else states
/// both sides as `diff_sentence` does.
fn diff_detail(d: &Value) -> String {
    let field = d["field"].as_str().unwrap_or("?");
    if field == "body" {
        return format!(
            "<p>body differs between cake and GitHub.</p><p class=\"muted\">cake's text:</p><pre>{}</pre><p class=\"muted\">GitHub's text:</p><pre>{}</pre>",
            esc(d["cake"].as_str().unwrap_or("")),
            esc(d["github"].as_str().unwrap_or(""))
        );
    }
    format!(
        "<p>{}: cake has {}; GitHub has {}.</p>",
        esc(field),
        esc(&diff_word(&d["cake"])),
        esc(&diff_word(&d["github"]))
    )
}

/// Design tokens live in `design/tokens.json` (the single source of truth, W3C Design Tokens
/// Community Group format) and are generated to `design/tokens.css` by `design/gen-tokens.ts`;
/// this `include_str!`s that generated file, so the pages and the Storybook build
/// (`design/storybook/`) read the same tokens and cannot drift: the ink outline and icing surface,
/// a fixed page background, and the six layer colours that each name one state. Dark mode swaps
/// only ink, icing, page, muted, bad and ok; a layer colour's own fill, and the dark-ink text on it
/// (`--on-layer`), stay the same in both themes, which is what keeps them at or above WCAG AA
/// (measured against the lightest layer, pink, at roughly 6:1), so text is never white on a layer
/// colour. Outlines and the hard offset shadow are always `--ink` too. No tracked uppercase on a
/// heading: lowercase in the rounded face is the cake voice. The rest of this constant (component
/// rules: `.card`, `.chip`, `.mark`, ...) is cake's own CSS, not a token and not generated.
pub(crate) const CSS: &str = concat!(
    include_str!("../../../design/tokens.css"),
    "*{box-sizing:border-box}html{background:var(--page)}\
body{background:var(--page);color:var(--ink);font:16px/1.5 system-ui,sans-serif;margin:0 auto;padding:12px;max-width:44rem}\
h1,h2,h3{font-family:var(--round);font-weight:800;line-height:1.2}\
a{color:var(--ink);text-decoration:underline;text-underline-offset:3px}a:focus-visible,button:focus-visible{outline:3px solid var(--fridge);outline-offset:2px}\
pre{background:var(--icing);border:var(--b) solid var(--ink);border-radius:var(--r);padding:8px;overflow-x:auto;white-space:pre-wrap;word-break:break-word}\
.card{background:var(--icing);border:var(--b) solid var(--ink);border-radius:var(--r);box-shadow:var(--drop);padding:10px 14px;margin:10px 0}\
.card:nth-of-type(odd){border-radius:14px 11px 13px 10px;rotate:-.35deg}\
.card:nth-of-type(even){border-radius:10px 13px 11px 14px;rotate:.3deg}\
.card>*{rotate:0deg}\
@media (prefers-reduced-motion:reduce),(prefers-contrast:more){.card{rotate:none!important}}\
.chip{display:inline-block;border:2px solid var(--ink);border-radius:99px;padding:1px 10px;margin:0 .3em .3em 0;font:700 .85rem var(--round);color:var(--ink);background:var(--icing)}\
.chip.pinned,.chip.iced,.chip.served,.chip.fridge,.chip.wip,.chip.bad{color:var(--on-layer)}.chip a{color:inherit}\
.chip.pinned{background:var(--pin)}.chip.iced{background:var(--iced)}.chip.served{background:var(--serve)}\
.chip.fridge{background:var(--fridge)}.chip.wip{background:var(--wip)}.chip.bad{background:var(--bad-chip)}\
.muted{color:var(--muted)}.bad{color:var(--bad)}.ok{color:var(--ok)}code{word-break:break-all}nav{margin-bottom:8px}\
.mark{height:1.2em;width:auto;vertical-align:-.2em}.mark-lg{width:84px;height:84px;display:block;margin:4px 0 8px}"
);

/// The brand images the pages use (assets/, cut from the sticker sheet), served from the binary:
/// the favicon, the mark, and the status marks (lock = pinned, check = iced, snowflake = fridge).
const ASSETS: &[(&str, &str, &[u8])] = &[
    ("favicon-32.png", "image/png", include_bytes!("../../../assets/favicon-32.png")),
    ("apple-touch-icon.png", "image/png", include_bytes!("../../../assets/apple-touch-icon.png")),
    ("mark.svg", "image/svg+xml", include_bytes!("../../../assets/mark.svg")),
    ("mark-pinned.png", "image/png", include_bytes!("../../../assets/mark-pinned.png")),
    ("mark-iced.png", "image/png", include_bytes!("../../../assets/mark-iced.png")),
    ("mark-fridge.png", "image/png", include_bytes!("../../../assets/mark-fridge.png")),
];

/// Alt text for the cake mark, shared by every page that shows it (assets/README.md keeps the
/// same text for the README and docs).
pub(crate) const MARK_ALT: &str = "cake: a slice of rainbow layer cake with white icing and sprinkles";

/// The bytes and content type at `path` (`/assets/<name>`, or the `/favicon.ico` browsers ask for
/// unprompted).
fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    let name = match path {
        "/favicon.ico" => "favicon-32.png",
        p => p.strip_prefix("/assets/")?,
    };
    ASSETS.iter().find(|(n, _, _)| *n == name).map(|(_, ct, b)| (*ct, *b))
}

/// A brand image at some CSS class (`mark`, inline with text, or `mark-lg`, the shop window's own
/// size), with its own alt text: a screen reader says what the picture is; the word beside it
/// says what it means.
pub(crate) fn mark_img(class: &str, file: &str, alt: &str) -> String {
    format!("<img class=\"{class}\" src=\"/assets/{file}\" alt=\"{alt}\">")
}

/// A status mark at the inline `mark` size (lock, check, snowflake beside a word).
fn mark(file: &str, alt: &str) -> String {
    mark_img("mark", file, alt)
}

/// `title` names the browser tab; `h1` is the page's own heading, which does not have to repeat
/// it (the target page's tab names the branch too, but its `<h1>` is just the repo).
fn page(title: &str, h1: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/mark.svg\"><link rel=\"icon\" type=\"image/png\" href=\"/assets/favicon-32.png\"><link rel=\"apple-touch-icon\" href=\"/assets/apple-touch-icon.png\"><title>{}</title><style>{CSS}</style></head><body><nav><a href=\"/\">cake</a></nav><h1>{}</h1>{body}</body></html>",
        esc(title),
        esc(h1)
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

    /// The open PR already recorded for `id`, read from the GitHub snapshot (never a live call):
    /// its number and `html_url`, matched by the slice's own branch name. `None` when there is no
    /// snapshot, or no open PR on that branch in it.
    fn open_pr(&self, w: &Wip, cut: &Cut, id: &str) -> Option<(u64, String)> {
        let (pulls, _) = self.snapshot(w)?;
        let v: Value = serde_json::from_str(&std::fs::read_to_string(pulls).ok()?).ok()?;
        let head = cake_gh::head_of(cut, id);
        v.as_array()?
            .iter()
            .find(|p| p["head"]["ref"].as_str() == Some(head.as_str()) && p["state"].as_str() == Some("open"))
            .map(|p| (p["number"].as_u64().unwrap_or(0), p["html_url"].as_str().unwrap_or("").to_string()))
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
            // a slice id may hold slashes (`pr/02-goldens-core`, as every plan served to GitHub has):
            // everything after `s/` is the id. Matching one segment only made each such link a 404.
            ["t", n, "s", id @ ..] if !id.is_empty() => {
                let i = self.idx(n)?;
                let id = id.join("/");
                self.cached(i, &format!("s/{id}"), || self.slice(i, &id))?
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

    /// The owners of the configured targets (e.g. `bdelanghe`, `empathic`), each repo's `owner`
    /// before the `/`, deduplicated: the shop window shows every repo of each one with the wip
    /// branch, not only the targets already set up.
    fn shop_owners(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .targets
            .wips
            .iter()
            .filter_map(|w| w.repo.split('/').next().map(str::to_string))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// `<shop_dir>/shop-<owner>.json`: exactly what `cake shop --owner <owner> --out
    /// shop-<owner>.json` writes, never read over the network here. `Err` in words, covering a
    /// missing `shop_dir`, a missing or unreadable file (no run has written one yet — the same
    /// shape as `self.snapshot` for a target's GitHub snapshot) and a malformed one.
    ///
    /// With the rows comes the snapshot's `observed` day (`None` for a file an older `cake shop`
    /// wrote, which did not record one) and the `branch` the snapshot looked for in every repo.
    #[allow(clippy::type_complexity)]
    fn shop_rows(&self, owner: &str) -> Result<(Vec<Value>, Option<String>, Option<String>), String> {
        let dir = self
            .shop_dir
            .as_ref()
            .ok_or_else(|| "no GitHub shop snapshot (cake shop --out writes one)".to_string())?;
        let path = dir.join(format!("shop-{owner}.json"));
        let text = std::fs::read_to_string(&path)
            .map_err(|_| "no GitHub shop snapshot (cake shop --out writes one)".to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{path:?}: {e}"))?;
        let rows = v["repos"]
            .as_array()
            .cloned()
            .ok_or_else(|| format!("{path:?}: no repos field"))?;
        Ok((
            rows,
            v["observed"].as_str().map(str::to_string),
            v["branch"].as_str().map(str::to_string),
        ))
    }

    /// A card for configured target `i`, linking to its page. The index always shows one per
    /// target the shop snapshot does not list, so `/t/N` is reachable whatever the snapshot holds.
    fn target_card(i: usize, w: &Wip) -> String {
        format!(
            "<div class=\"card\"><p><a href=\"/t/{i}\">{}</a></p><p class=\"muted\">plan branch {}</p><p>{}</p></div>",
            esc(&w.repo),
            esc(&w.branch),
            changeling_diff(&w.repo, None, &w.branch)
        )
    }

    /// One repo card for the shop window: the fields GitHub's own repo list shows (name,
    /// visibility, description, language, open PRs, last pushed) plus cake's own (ahead/behind
    /// the default branch, and whether it has a plan here already) — read entirely from the one
    /// `cake shop` call for its owner, no further request per repo.
    fn shop_card(&self, owner: &str, branch: Option<&str>, r: &Value) -> String {
        let name = r["repo"].as_str().unwrap_or("");
        let target = self
            .targets
            .wips
            .iter()
            .position(|w| w.repo == format!("{owner}/{name}"));
        let visibility = if r["private"].as_bool().unwrap_or(false) { "private" } else { "public" };
        let status = r["status"].as_str().unwrap_or("");
        let (ahead, behind) = (r["ahead_by"].as_u64().unwrap_or(0), r["behind_by"].as_u64().unwrap_or(0));
        let default_branch = r["default_branch"].as_str().unwrap_or("");
        let last_commit = r["last_commit"].as_str().unwrap_or("").get(..10).unwrap_or("");
        let pushed = r["pushed_at"].as_str().unwrap_or("");
        let pushed = pushed.get(..10).unwrap_or(pushed);
        let (ready, draft) = (r["prs_ready"].as_u64().unwrap_or(0), r["prs_draft"].as_u64().unwrap_or(0));
        let mut b = String::new();
        b += "<div class=\"card\">";
        b += &format!(
            "<p><b>{}</b> <span class=\"chip\">{}</span></p>",
            esc(name),
            esc(visibility)
        );
        if let Some(d) = r["description"].as_str().filter(|d| !d.is_empty()) {
            b += &format!("<p>{}</p>", esc(d));
        }
        if let Some(l) = r["language"].as_str() {
            b += &format!("<p class=\"muted\">written in {}</p>", esc(l));
        }
        b += &format!(
            "<p>{}: {ahead} ahead and {behind} behind {}, last commit {}; the repo was last pushed {}.</p>",
            esc(status),
            esc(default_branch),
            esc(last_commit),
            esc(pushed)
        );
        b += &format!(
            "<p>{ready} open pull request(s) ready for review, {draft} still in draft.</p>"
        );
        b += &match target {
            Some(i) => format!("<p><a href=\"/t/{i}\">has a cake plan</a></p>"),
            None => "<p class=\"muted\">no cake plan yet</p>".into(),
        };
        // the wip's whole diff against the default branch, read in Changeling (no PR needed)
        if let Some(branch) = branch.filter(|_| !name.is_empty()) {
            let base = Some(default_branch).filter(|d| !d.is_empty());
            b += &format!(
                "<p>{}</p>",
                changeling_diff(&format!("{owner}/{name}"), base, branch)
            );
        }
        b += "</div>";
        b
    }

    /// cake shop: the mark, how cake works in five steps plus the handoff to Changeling, then a
    /// shop window of every owner's repos that have the wip branch. No prices, carts or sales —
    /// this is a window to look through, not a storefront to buy from.
    fn index(&self) -> String {
        let mut b = mark_img("mark-lg", "mark.svg", MARK_ALT);
        b += "<p>A shop window over the slices in flight: read what each one is for, and follow the ones that are ready into Changeling.</p>";
        b += "<h2>How cake works</h2><ol>";
        b += "<li>wip: one commit holds everything in flight, on a branch named wip/&lt;you&gt;.</li>";
        b += "<li>plan: slices carve that one commit by intent, each named for what it changes.</li>";
        b += "<li>ice: every hunk gets a home; a plan that leaves one out is not iced.</li>";
        b += "<li>bake: each slice builds on its own, so a broken slice never ships with the rest.</li>";
        b += "<li>serve: pull requests open on GitHub, one per slice.</li>";
        b += "<li>review and land: follow a served slice into <a href=\"https://changeling.tail556f5b.ts.net\">Changeling</a> — cake does not grow its own review screen.</li>";
        b += "</ol>";
        b += "<h2>Shop window</h2>";
        let owners = self.shop_owners();
        if owners.is_empty() {
            b += "<p class=\"muted\">no target is configured yet, so there is no owner to show</p>";
        }
        for owner in &owners {
            b += &format!("<h3>{}</h3>", esc(owner));
            match self.shop_rows(owner) {
                Ok((rows, observed, branch)) => {
                    b += &match &observed {
                        Some(day) => format!(
                            "<p class=\"muted\">GitHub data observed {}.</p>",
                            esc(day)
                        ),
                        None => "<p class=\"muted\">GitHub data of unknown age (its snapshot records no day).</p>".into(),
                    };
                    if rows.is_empty() {
                        b += &format!(
                            "<p class=\"muted\">no repo of {} has your wip branch yet</p>",
                            esc(owner)
                        );
                    }
                    for r in &rows {
                        b += &self.shop_card(owner, branch.as_deref(), r);
                    }
                    // a configured target the snapshot does not list (another branch name, added
                    // since, archived) still gets its card: the index is the only way to /t/N
                    for (i, w) in self.targets.wips.iter().enumerate() {
                        let listed = rows.iter().any(|r| {
                            format!("{owner}/{}", r["repo"].as_str().unwrap_or("")) == w.repo
                        });
                        if w.repo.starts_with(&format!("{owner}/")) && !listed {
                            b += &Self::target_card(i, w);
                        }
                    }
                }
                Err(e) => {
                    b += &format!(
                        "<p class=\"bad\">GitHub data for {} is unavailable right now ({}); showing only the targets already configured here.</p>",
                        esc(owner),
                        esc(&e)
                    );
                    for (i, w) in self.targets.wips.iter().enumerate() {
                        if w.repo.starts_with(&format!("{owner}/")) {
                            b += &Self::target_card(i, w);
                        }
                    }
                }
            }
        }
        page("cake shop", "cake shop", &b)
    }

    fn target(&self, i: usize) -> Result<String> {
        let w = self.wip(i)?;
        let cut = self.cut(w)?;
        let pins = self.pins(w)?;
        let shown = self.verb(w, &["show"]);
        let mut b = format!(
            "<p class=\"muted\">branch {}</p><p>{}</p>{PROVENANCE}",
            esc(&w.branch),
            changeling_diff(&w.repo, cut.meta.trunk.as_deref(), &w.branch)
        );
        b += "<h2>Slices</h2>";
        b += &match &shown {
            Ok(v) if v["iced"] == true => {
                format!("<p class=\"ok\">{} iced: every hunk has a home.</p>", mark("mark-iced.png", "check mark icon"))
            }
            Ok(v) => format!("<p class=\"bad\">not iced: {}</p>", esc(&v["reasons"].to_string())),
            Err(e) => plain_error("The slices", &e),
        };
        // stacks: each chain bottom first; a slice that stands on the trunk starts one. The
        // heading names what the chain stands on instead of repeating the bare word "stack".
        let parents = cut.parents();
        let m = cut.slices.len();
        let base_name = cut.meta.trunk.as_deref().or(cut.meta.base.as_deref()).unwrap_or("the trunk");
        for (top, _) in cut.slices.iter().enumerate() {
            if parents.iter().any(|p| *p == Some(top)) {
                continue; // not a top of a chain
            }
            let chain = cut.chain_of(top);
            let bottom = &cut.slices[chain[0]];
            b += &format!(
                "<h3>On {}, starting with {}</h3><ol>",
                esc(base_name),
                esc(bottom.outcome.as_deref().unwrap_or(&bottom.title))
            );
            for s in chain {
                let sl = &cut.slices[s];
                let mut state = String::new();
                if pins.get(&sl.id).is_some() {
                    state += &format!(" <span class=\"chip pinned\">{} pinned</span>", mark("mark-pinned.png", "lock icon"));
                }
                if let Some((n, url)) = self.open_pr(w, &cut, &sl.id) {
                    state += &format!(" <span class=\"chip served\">served as <a href=\"{}\">PR #{n} on GitHub</a></span>", esc(&url));
                }
                b += &format!(
                    "<li><a href=\"/t/{i}/s/{}\">{}/{m} {}</a>{state}</li>",
                    esc(&sl.id),
                    s + 1,
                    esc(sl.outcome.as_deref().unwrap_or(&sl.title))
                );
            }
            b += "</ol>";
        }
        // drift summary: one sentence per difference, never the raw JSON (full texts are on the
        // slice page)
        b += "<h2>Differences from GitHub</h2>";
        match self.served(w) {
            Ok((v, true)) => {
                let d = v["differences"].as_array().cloned().unwrap_or_default();
                if d.is_empty() {
                    b += "<p class=\"ok\">no drift from the GitHub snapshot</p>";
                } else {
                    b += &format!("<p class=\"bad\">{} difference(s) from the GitHub snapshot:</p><ul>", d.len());
                    for x in &d {
                        b += &format!("<li>{}</li>", esc(&diff_sentence(x)));
                    }
                    b += "</ul><p class=\"muted\">The full text of a body difference is on its own slice page.</p>";
                }
            }
            Ok((_, false)) => b += "<p class=\"muted\">no GitHub snapshot: drift unknown</p>",
            Err(e) => b += &plain_error("The differences from GitHub", &e),
        }
        b += &format!(
            "<h2>Fridge</h2><p>{} Hunks held back on purpose, nothing lost. <a href=\"/t/{i}/fridge\">See what is in the fridge</a>.</p>",
            mark("mark-fridge.png", "snowflake icon")
        );
        b += &format!(
            "<h2>Pins</h2><p>Slices whose tree and body are locked in and will not move. <a href=\"/t/{i}/pins\">See what is pinned</a>.</p>"
        );
        Ok(page(&format!("{} {}", w.repo, w.branch), &w.repo, &b))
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
            Err(e) => b += &plain_error("This slice's hunks", &e),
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
                            b += &diff_detail(x);
                        }
                    }
                }
            }
            Err(e) => b += &plain_error("This slice's pull request text", &e),
        }
        Ok(Some(page(&format!("{id}: {}", sl.title), &sl.title, &b)))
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
        Ok(page(&format!("fridge: {}", w.branch), "fridge", &b))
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
        Ok(page(&format!("pins: {}", w.branch), "pins", &b))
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
            let body = page(status, status, "<p>refused</p>");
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
            && let Some((content_type, bytes)) = asset(path)
        {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: public, max-age=86400\r\nConnection: close\r\nAllow: GET, HEAD\r\n\r\n",
                bytes.len()
            );
            s.write_all(head.as_bytes())?;
            if method != "HEAD" {
                s.write_all(bytes)?;
            }
            drain(&mut s);
            return Ok(());
        }
        let (status, body) = if method != "GET" && method != "HEAD" {
            ("405 Method Not Allowed", page("405", "405", "<p>read-only: GET only</p>"))
        } else {
            match self.route(path) {
                Ok(Some(b)) => ("200 OK", b),
                Ok(None) => ("404 Not Found", page("404", "404", "<p>not found</p>")),
                Err(e) => (
                    "500 Internal Server Error",
                    page("error", "error", &plain_error("This page", &e)),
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

    pub fn new(cake: String, targets: Targets, allow_hosts: Vec<String>, shop_dir: Option<PathBuf>) -> Ui {
        Ui {
            cake,
            targets,
            allow_hosts: allow_hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect(),
            shop_dir,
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
