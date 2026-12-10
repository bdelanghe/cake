//! `cake gh write`: the few GitHub writes a job makes (Praxis sends them here), each one written
//! at most once.
//!
//! - `comment --github-repo o/r --pr N (--body-file F | --body-stdin)`: a comment on the pull
//!   request; prints its URL.
//! - `labels --github-repo o/r --pr N [--add L]... [--remove L]...`: adds and removes labels that
//!   already exist (no label is created); prints `o/r#N labels: +a -b`.
//! - `draft-pr --github-repo o/r --head BRANCH [--base B] --title T --body-file F`: opens a DRAFT
//!   pull request, unless one is already open from that head (then it prints that one and creates
//!   nothing); prints its URL.
//!
//! Nothing else: no merge, no ready, no review, no close, no push. Landing stays with `cake land`.
//!
//! Policy, before anything is sent (exit 2, with the reason): the repository's owner must be in
//! [`WRITE_OWNERS`], a compiled list no flag or variable widens; an Empathic repository is refused
//! (by name, as `standing::is_empathic` reads one); a body is at most [`MAX_BODY`] bytes; a title is
//! one line; branch and label names are checked.
//!
//! Metered as `cake gh read` is: `GET /rate_limit` first (outside the hourly limits), then
//! `cake budget`'s rule on the REST pool (and the GraphQL pool too for `draft-pr`, which reads the
//! open pull requests of its head in one GraphQL query): a write that would cut into the reserve is
//! refused with exit 75, `the shared GitHub budget is spent: ...; nothing was sent`. A rate limit
//! that cannot be read sends nothing.
//!
//! Once only. Each write has a key: the sha256 of the verb, the repository (lowercased), the target
//! (the pull request's number, or the head branch) and the normalized payload ([`Write::key`]).
//! The ledger, `gh-writes.jsonl` beside the hook's `vcs-writes.jsonl` (`$XDG_STATE_HOME/cake/`),
//! holds one JSON line per step, under an exclusive lock the operating system holds for the whole
//! write: `sending` before the write is sent, `done` (with the URL or number) after GitHub answers.
//! Never the body. A key that is `done` prints its first result and sends nothing. A key left at
//! `sending` (a crash, or an error answer, between the write and its record) is looked for on
//! GitHub first: a comment carries its key as a hidden last line, `<!-- cake-write:<key> -->`, and
//! the pull request's comments are searched for it; labels are done when every added label is on
//! the pull request and no removed one is; a draft pull request is the open one on its head. Found,
//! it is recorded and printed and nothing is written again; not found, it is written.

use std::collections::HashMap;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;

/// The only owners cake gh write writes for, compared lowercased. Compiled in: no flag or
/// environment variable widens it.
pub const WRITE_OWNERS: &[&str] = &["bdelanghe"];
/// The exit status of a write the policy refused: nothing was sent.
pub const POLICY: i32 = 2;
/// The exit status of a write the budget refused (EX_TEMPFAIL): nothing was sent.
pub const REFUSED: i32 = crate::gh_read::REFUSED;
/// At most this many bytes of body are sent (a comment's with its marker line): GitHub keeps no more.
pub const MAX_BODY: usize = 65536;
/// At most this many pages of 100 are read when looking for a write that may already be there.
pub const MAX_PAGES: u32 = 30;

const USAGE: &str = "usage: cake gh write comment --github-repo o/r --pr N (--body-file F | --body-stdin) | labels --github-repo o/r --pr N [--add L]... [--remove L]... | draft-pr --github-repo o/r --head BRANCH [--base B] --title T --body-file F; each with [--for background|key-run] [--github gh] [--json]";

/// What one write does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// `body` normalized ([`normalize`]), without the marker line
    Comment { pr: u64, body: String },
    /// each sorted, without repeats
    Labels { pr: u64, add: Vec<String>, remove: Vec<String> },
    /// `base` as given (none: the repository's default branch, read when it is opened)
    DraftPr { head: String, base: Option<String>, title: String, body: String },
}

/// One write to one repository (`owner/name`, lowercased).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub repo: String,
    pub what: What,
}

impl Write {
    pub fn verb(&self) -> &'static str {
        match self.what {
            What::Comment { .. } => "comment",
            What::Labels { .. } => "labels",
            What::DraftPr { .. } => "draft-pr",
        }
    }

    /// What the key is the hash of: one JSON array of the verb, the repository, the target and the
    /// normalized payload. A comment: its body. Labels: the add set and the remove set. A draft
    /// pull request: its title and its base as given (`""` when none); not its body.
    pub fn key_input(&self) -> Value {
        match &self.what {
            What::Comment { pr, body } => json!(["comment", self.repo, pr, body]),
            What::Labels { pr, add, remove } => json!(["labels", self.repo, pr, add, remove]),
            What::DraftPr { head, base, title, .. } => {
                json!(["draft-pr", self.repo, head, title, base.as_deref().unwrap_or("")])
            }
        }
    }

    /// The write's key: the sha256 (hex) of [`Write::key_input`]'s compact JSON.
    pub fn key(&self) -> String {
        cake_core::pins::sha256(&self.key_input().to_string())
    }

    /// The pools this write spends from.
    pub fn pools(&self) -> &'static [&'static str] {
        match self.what {
            What::DraftPr { .. } => &["rest", "graphql"],
            _ => &["rest"],
        }
    }

    /// One ledger line for this write: never its body.
    fn line(&self, key: &str, ts: u64, state: &str, more: Value) -> Value {
        let mut v = json!({"ts": ts, "key": key, "state": state, "verb": self.verb(), "repo": self.repo});
        match &self.what {
            What::Comment { pr, .. } | What::Labels { pr, .. } => v["number"] = json!(pr),
            What::DraftPr { head, .. } => v["head"] = json!(head),
        }
        if let Value::Object(m) = more {
            for (k, x) in m {
                v[k.as_str()] = x;
            }
        }
        v
    }
}

/// A body as it is keyed and sent: line endings as `\n`, trailing whitespace trimmed.
pub fn normalize(raw: &str) -> String {
    raw.replace("\r\n", "\n").replace('\r', "\n").trim_end().to_string()
}

/// The hidden line a comment carries its key in.
pub fn marker(key: &str) -> String {
    format!("<!-- cake-write:{key} -->")
}

/// A comment's body as sent: the body, a blank line, the marker on its own line.
pub fn comment_body(body: &str, key: &str) -> String {
    format!("{body}\n\n{}", marker(key))
}

/// `s` as one path segment: everything but `A-Z a-z 0-9 - . _ ~` percent-encoded.
pub fn segment(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// A branch name git and GitHub both take: no space or control character, none of `~^:?*[\`, no
/// `..`, `//` or `@{`, no part starting with `.` or ending in `.lock`, not starting with `-` or `/`,
/// not ending with `/` or `.`, not `@`, at most 255 bytes.
pub fn valid_branch(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 255
        && b != "@"
        && !b.starts_with('-')
        && !b.starts_with('/')
        && !b.ends_with('/')
        && !b.ends_with('.')
        && !b.contains("..")
        && !b.contains("//")
        && !b.contains("@{")
        && b.bytes().all(|c| c > b' ' && c != 0x7f && !b"~^:?*[\\".contains(&c))
        && b.split('/').all(|p| !p.starts_with('.') && !p.ends_with(".lock"))
}

/// The repository's `owner/name`, lowercased, when cake gh write may write there; else why not.
pub fn policy(repo: &str) -> Result<String, String> {
    let r = cake_sign::repo_name(repo).map_err(|e| format!("--github-repo: {e}"))?;
    // the Empathic rule by name, as standing::is_empathic and stand --push read one
    if r.starts_with("empathic/") {
        return Err(format!(
            "{r} is an Empathic repository: cake gh write never writes there"
        ));
    }
    let owner = r.split_once('/').map(|(o, _)| o).unwrap_or("");
    if !WRITE_OWNERS.contains(&owner) {
        return Err(format!(
            "{owner} is not an owner cake gh write writes for (only {}; a compiled list, no flag or variable widens it)",
            WRITE_OWNERS.join(", ")
        ));
    }
    Ok(r)
}

/// The values of every `name` in `args`; a `name` with no value after it (or an empty one, or
/// another flag) is refused.
fn all(args: &[String], name: &str) -> Result<Vec<String>, String> {
    let mut v = vec![];
    for (i, a) in args.iter().enumerate() {
        if a == name {
            match args.get(i + 1) {
                Some(x) if !x.is_empty() && !x.starts_with("--") => v.push(x.clone()),
                _ => return Err(format!("{name} is given without a value")),
            }
        }
    }
    Ok(v)
}

/// The value of `name`, given at most once.
fn one(args: &[String], name: &str) -> Result<Option<String>, String> {
    let mut v = all(args, name)?;
    if v.len() > 1 {
        return Err(format!("{name} is given more than once"));
    }
    Ok(v.pop())
}

fn pr_of(args: &[String]) -> Result<u64, String> {
    let n = one(args, "--pr")?.ok_or("--pr N is needed")?;
    n.parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("--pr takes a pull request number, got {n:?}"))
}

/// The body from `--body-file F`, or stdin with `--body-stdin` (when `stdin_ok`), normalized and
/// not empty.
fn body_of(args: &[String], stdin: &mut dyn Read, stdin_ok: bool) -> Result<String, String> {
    let file = one(args, "--body-file")?;
    let from_stdin = stdin_ok && args.iter().any(|a| a == "--body-stdin");
    let raw = match (file, from_stdin) {
        (Some(_), true) => return Err("give --body-file F or --body-stdin, not both".into()),
        (Some(f), false) => std::fs::read_to_string(&f)
            .map_err(|e| format!("could not read --body-file {f} ({e})"))?,
        (None, true) => {
            let mut s = String::new();
            stdin
                .read_to_string(&mut s)
                .map_err(|e| format!("could not read the body from stdin ({e})"))?;
            s
        }
        (None, false) if stdin_ok => return Err("--body-file F or --body-stdin is needed".into()),
        (None, false) => return Err("--body-file F is needed".into()),
    };
    let body = normalize(&raw);
    if body.is_empty() {
        return Err("the body is empty".into());
    }
    Ok(body)
}

fn too_long(n: usize, what: &str) -> Result<(), String> {
    if n > MAX_BODY {
        return Err(format!("the body is {n} bytes{what}; at most {MAX_BODY} are sent"));
    }
    Ok(())
}

fn label_of(l: &str) -> Result<String, String> {
    let t = l.trim();
    if t.is_empty() || t.chars().any(char::is_control) || t.chars().count() > 50 {
        return Err(format!("{l:?} is not a label name (one line, at most 50 characters)"));
    }
    Ok(t.to_string())
}

/// `cake gh write <verb> ...` read into one [`Write`], every policy check passed; else why not.
/// `args` starts `gh write <verb>`.
pub fn parse(args: &[String], stdin: &mut dyn Read) -> Result<Write, String> {
    let verb = args.get(2).map(String::as_str);
    if !matches!(verb, Some("comment" | "labels" | "draft-pr")) {
        return Err(USAGE.into());
    }
    let repo = one(args, "--github-repo")?.ok_or("--github-repo o/r is needed")?;
    let repo = policy(&repo)?;
    let what = match verb {
        Some("comment") => {
            let pr = pr_of(args)?;
            let body = body_of(args, stdin, true)?;
            // the marker's length is the same for every key
            too_long(comment_body(&body, &"0".repeat(64)).len(), " with cake's marker line")?;
            What::Comment { pr, body }
        }
        Some("labels") => {
            let pr = pr_of(args)?;
            let set = |name: &str| -> Result<Vec<String>, String> {
                let mut v = all(args, name)?.iter().map(|l| label_of(l)).collect::<Result<Vec<_>, _>>()?;
                v.sort();
                v.dedup();
                Ok(v)
            };
            let (add, remove) = (set("--add")?, set("--remove")?);
            if add.is_empty() && remove.is_empty() {
                return Err("labels needs --add L or --remove L (repeatable)".into());
            }
            if let Some(both) = add.iter().find(|a| remove.contains(a)) {
                return Err(format!("{both:?} is both added and removed"));
            }
            What::Labels { pr, add, remove }
        }
        _ => {
            let branch = |name: &str| -> Result<Option<String>, String> {
                match one(args, name)? {
                    Some(b) if !valid_branch(&b) => Err(format!("{name} {b:?} is not a branch name")),
                    b => Ok(b),
                }
            };
            let head = branch("--head")?.ok_or("--head BRANCH is needed")?;
            let base = branch("--base")?;
            let raw = one(args, "--title")?.ok_or("--title T is needed")?;
            let title = raw.trim().to_string();
            if title.is_empty() || title.contains(['\n', '\r']) || title.chars().count() > 256 {
                return Err("the title is one line of at most 256 characters".into());
            }
            let body = body_of(args, stdin, false)?;
            too_long(body.len(), "")?;
            What::DraftPr { head, base, title, body }
        }
    };
    Ok(Write { repo, what })
}

/// May `who` spend from each of `names` now? `cake budget`'s rule; when not, the refusal, which
/// says what is left and when it resets.
pub fn may_write(pools: &[budget::Pool], who: budget::Caller, now: u64, names: &[&str]) -> Result<(), String> {
    for name in names {
        let Some(pool) = pools.iter().find(|p| p.name == *name) else {
            return Err(format!("GitHub's rate limit names no {name} pool; nothing was sent"));
        };
        if let budget::Verdict::Wait { .. } = budget::verdict(pool, who) {
            return Err(format!(
                "the shared GitHub budget is spent: {}; nothing was sent",
                budget::line(pool, who, now)
            ));
        }
    }
    Ok(())
}

/// The last line of each key in a ledger's text. A line that does not parse (one cut short by a
/// crash) is skipped.
pub fn fold(text: &str) -> HashMap<String, Value> {
    let mut m = HashMap::new();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        let Some(k) = v["key"].as_str().map(String::from) else {
            continue;
        };
        m.insert(k, v);
    }
    m
}

/// The ledger, open and locked (an exclusive lock the operating system holds until it is dropped,
/// however the run ends).
pub struct Ledger {
    file: std::fs::File,
    /// whether the file ends at a line's end (a crash may have cut the last line short)
    ends_clean: bool,
    last: HashMap<String, Value>,
}

impl Ledger {
    /// `gh-writes.jsonl` beside the hook's write log: `$XDG_STATE_HOME/cake/` (`~/.local/state`
    /// without the variable).
    pub fn default_path() -> Option<PathBuf> {
        crate::hook::default_log().map(|l| l.with_file_name("gh-writes.jsonl"))
    }

    /// Opens (or makes: the folder 0700, the file 0600) and locks the ledger at `path`, waiting for
    /// another write that holds it.
    pub fn open(path: &Path) -> Result<Ledger> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(d)
                .with_context(|| format!("make {}", d.display()))?;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        file.lock().with_context(|| format!("lock {}", path.display()))?;
        let mut text = String::new();
        (&file)
            .read_to_string(&mut text)
            .with_context(|| format!("read {}", path.display()))?;
        Ok(Ledger {
            ends_clean: text.is_empty() || text.ends_with('\n'),
            last: fold(&text),
            file,
        })
    }

    /// The state of `key`: `sending`, `done`, or none.
    pub fn state(&self, key: &str) -> Option<&str> {
        self.last.get(key).and_then(|v| v["state"].as_str())
    }

    /// The `done` line of `key`.
    pub fn done(&self, key: &str) -> Option<&Value> {
        self.last.get(key).filter(|&v| v["state"] == "done")
    }

    /// Appends one line and waits for it to reach the disk.
    pub fn append(&mut self, line: &Value) -> Result<()> {
        let mut s = String::new();
        if !self.ends_clean {
            s.push('\n');
        }
        s.push_str(&line.to_string());
        s.push('\n');
        (&self.file).write_all(s.as_bytes())?;
        self.file.sync_data()?;
        self.ends_clean = true;
        if let Some(k) = line["key"].as_str() {
            self.last.insert(k.to_string(), line.clone());
        }
        Ok(())
    }
}

fn send(url: &str, method: &str, path: &str, body: Value) -> Result<(u16, Value)> {
    cake_gh::client::send(
        url,
        &cake_gh::Request {
            method: method.into(),
            path: path.into(),
            body,
            slice: None,
        },
    )
}

/// Every item of a paged `GET path?per_page=100&page=P` until `found` says yes (that item) or a
/// page is short (none). An error when GitHub does not answer with a list, or after [`MAX_PAGES`].
fn find_paged(url: &str, path: &str, mut found: impl FnMut(&Value) -> bool) -> Result<Option<Value>> {
    for page in 1..=MAX_PAGES {
        let p = format!("{path}?per_page=100&page={page}");
        let (st, v) = send(url, "GET", &p, Value::Null)?;
        let Some(items) = v.as_array().filter(|_| st < 300) else {
            bail!("GET {p} -> {st}: {v}; nothing was written");
        };
        if let Some(x) = items.iter().find(|&x| found(x)) {
            return Ok(Some(x.clone()));
        }
        if items.len() < 100 {
            return Ok(None);
        }
    }
    bail!("could not read all of {path} ({MAX_PAGES} pages of 100); nothing was written")
}

/// What became of a write.
enum Step {
    /// written now, or found written: the `done` line recorded
    Done(Value),
    /// a pull request already open on the head, not one this key made: printed, not recorded
    Open(Value),
    /// refused after reading GitHub (a label that does not exist): nothing was written
    Refused(String),
}

fn comment(url: &str, w: &Write, pr: u64, body: &str, key: &str, ledger: &mut Ledger, now: u64) -> Result<Step> {
    let repo = &w.repo;
    if ledger.state(key) == Some("sending") {
        let m = marker(key);
        let path = format!("/repos/{repo}/issues/{pr}/comments");
        if let Some(c) = find_paged(url, &path, |c| c["body"].as_str().is_some_and(|b| b.contains(&m)))? {
            eprintln!("cake gh write: the comment is already on {repo}#{pr} (found by its marker); nothing was written");
            let rec = w.line(key, now, "done", json!({"url": c["html_url"], "id": c["id"]}));
            ledger.append(&rec)?;
            return Ok(Step::Done(rec));
        }
    }
    ledger.append(&w.line(key, now, "sending", json!({})))?;
    let path = format!("/repos/{repo}/issues/{pr}/comments");
    let (st, v) = send(url, "POST", &path, json!({"body": comment_body(body, key)}))?;
    if st >= 300 {
        bail!("POST {path} -> {st}: {v}; the ledger keeps it as sending, so a retry looks on GitHub first");
    }
    let rec = w.line(key, now, "done", json!({"url": v["html_url"], "id": v["id"]}));
    ledger.append(&rec)?;
    Ok(Step::Done(rec))
}

fn labels(
    url: &str,
    w: &Write,
    pr: u64,
    (add, remove): (&[String], &[String]),
    key: &str,
    ledger: &mut Ledger,
    now: u64,
) -> Result<Step> {
    let repo = &w.repo;
    let done = || w.line(key, now, "done", json!({"added": add, "removed": remove}));
    if ledger.state(key) == Some("sending") {
        let mut on = vec![];
        let path = format!("/repos/{repo}/issues/{pr}/labels");
        find_paged(url, &path, |l| {
            if let Some(n) = l["name"].as_str() {
                on.push(n.to_lowercase());
            }
            false
        })?;
        let has = |l: &String| on.contains(&l.to_lowercase());
        if add.iter().all(has) && !remove.iter().any(has) {
            eprintln!("cake gh write: {repo}#{pr} already has these labels; nothing was written");
            let rec = done();
            ledger.append(&rec)?;
            return Ok(Step::Done(rec));
        }
    }
    // GitHub makes a label it does not know when one is added: only labels that exist are added
    for a in add {
        let path = format!("/repos/{repo}/labels/{}", segment(a));
        let (st, v) = send(url, "GET", &path, Value::Null)?;
        if st == 404 {
            return Ok(Step::Refused(format!(
                "there is no label {a:?} in {repo}: cake gh write adds only labels that exist and creates none"
            )));
        }
        if st >= 300 {
            bail!("GET {path} -> {st}: {v}; nothing was written");
        }
    }
    ledger.append(&w.line(key, now, "sending", json!({})))?;
    if !add.is_empty() {
        let path = format!("/repos/{repo}/issues/{pr}/labels");
        let (st, v) = send(url, "POST", &path, json!({"labels": add}))?;
        if st >= 300 {
            bail!("POST {path} -> {st}: {v}; the ledger keeps it as sending, so a retry looks on GitHub first");
        }
    }
    for r in remove {
        let path = format!("/repos/{repo}/issues/{pr}/labels/{}", segment(r));
        let (st, v) = send(url, "DELETE", &path, Value::Null)?;
        // 404: the label is not on the pull request, which is what was asked
        if st >= 300 && st != 404 {
            bail!("DELETE {path} -> {st}: {v}; the ledger keeps it as sending, so a retry looks on GitHub first");
        }
    }
    let rec = done();
    ledger.append(&rec)?;
    Ok(Step::Done(rec))
}

fn draft_pr(
    url: &str,
    w: &Write,
    (head, base, title, body): (&str, Option<&str>, &str, &str),
    key: &str,
    ledger: &mut Ledger,
    now: u64,
) -> Result<Step> {
    let repo = &w.repo;
    let q = crate::gh_read::query(repo, &[], &[head.to_string()])?;
    let data = crate::gh_graphql(url, &q)?;
    let open = data["repository"]["h0"]["nodes"].as_array().cloned().unwrap_or_default();
    if let Some(p) = open.first() {
        if ledger.state(key) == Some("sending") {
            eprintln!("cake gh write: the draft pull request is already open from {head}; nothing was created");
            let rec = w.line(key, now, "done", json!({"url": p["url"], "number": p["number"]}));
            ledger.append(&rec)?;
            return Ok(Step::Done(rec));
        }
        eprintln!("cake gh write: {repo} already has an open pull request from {head}; nothing was created");
        return Ok(Step::Open(json!({"repo": repo, "head": head, "url": p["url"], "number": p["number"]})));
    }
    let base = match base {
        Some(b) => b.to_string(),
        None => cake_gh::client::default_branch(url, repo)?,
    };
    ledger.append(&w.line(key, now, "sending", json!({})))?;
    let path = format!("/repos/{repo}/pulls");
    let (st, v) = send(
        url,
        "POST",
        &path,
        json!({"title": title, "head": head, "base": base, "body": body, "draft": true}),
    )?;
    if st >= 300 {
        bail!("POST {path} -> {st}: {v}; the ledger keeps it as sending, so a retry looks on GitHub first");
    }
    let rec = w.line(key, now, "done", json!({"url": v["html_url"], "number": v["number"]}));
    ledger.append(&rec)?;
    Ok(Step::Done(rec))
}

/// What is printed for a write's result: the URL; for labels, `o/r#N labels: +a -b`.
fn shown(rec: &Value) -> String {
    if rec["verb"] == "labels" {
        let words = |k: &str, sign: char| -> Vec<String> {
            rec[k].as_array().into_iter().flatten().filter_map(|l| l.as_str()).map(|l| format!("{sign}{l}")).collect()
        };
        let mut all = words("added", '+');
        all.extend(words("removed", '-'));
        return format!("{}#{} labels: {}", rec["repo"].as_str().unwrap_or(""), rec["number"], all.join(" "));
    }
    rec["url"].as_str().unwrap_or("").to_string()
}

/// `cake gh write ...` (`args` starts `gh write`): the status to exit with.
pub fn main(args: &[String], now: u64, as_json: bool) -> Result<i32> {
    let w = match parse(args, &mut std::io::stdin()) {
        Ok(w) => w,
        Err(why) if why.starts_with("usage:") => {
            eprintln!("{why}");
            return Ok(POLICY);
        }
        Err(why) => {
            eprintln!("cake gh write: {why}; nothing was sent");
            return Ok(POLICY);
        }
    };
    let who = match one(args, "--for").map_err(|e| anyhow!("cake gh write: {e}; nothing was sent"))?.as_deref() {
        None | Some("background") => budget::Caller::Background,
        Some("key-run") => budget::Caller::KeyRun,
        Some(other) => {
            eprintln!("cake gh write: --for takes `background` or `key-run`, not {other:?}; nothing was sent");
            return Ok(POLICY);
        }
    };
    let url = one(args, "--github")
        .map_err(|e| anyhow!("cake gh write: {e}; nothing was sent"))?
        .unwrap_or_else(|| "gh".into());
    let key = w.key();
    let Some(path) = Ledger::default_path() else {
        bail!("cake gh write: neither XDG_STATE_HOME nor HOME is set, so no ledger keeps the write to once; nothing was sent");
    };
    let mut ledger =
        Ledger::open(&path).map_err(|e| anyhow!("cake gh write: the ledger: {e:#}; nothing was sent"))?;
    if let Some(rec) = ledger.done(&key) {
        eprintln!("cake gh write: already written (cake-write {}); nothing was sent", &key[..12]);
        println!("{}", if as_json { rec.to_string() } else { shown(rec) });
        return Ok(0);
    }
    // a rate limit that cannot be read is not taken as room left
    let pools = budget::read(&url)
        .map_err(|e| anyhow!("cake gh write: could not read GitHub's rate limit ({e}); nothing was sent"))?;
    if let Err(why) = may_write(&pools, who, now, w.pools()) {
        eprintln!("cake gh write: {why}");
        return Ok(REFUSED);
    }
    let step = match &w.what {
        What::Comment { pr, body } => comment(&url, &w, *pr, body, &key, &mut ledger, now)?,
        What::Labels { pr, add, remove } => {
            labels(&url, &w, *pr, (add.as_slice(), remove.as_slice()), &key, &mut ledger, now)?
        }
        What::DraftPr { head, base, title, body } => draft_pr(
            &url,
            &w,
            (head.as_str(), base.as_deref(), title.as_str(), body.as_str()),
            &key,
            &mut ledger,
            now,
        )?,
    };
    match step {
        Step::Refused(why) => {
            eprintln!("cake gh write: {why}; nothing was written");
            Ok(POLICY)
        }
        Step::Done(rec) | Step::Open(rec) => {
            println!("{}", if as_json { rec.to_string() } else { shown(&rec) });
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::{Caller, Pool};

    const NOW: u64 = 1_797_001_911;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| a.to_string()).collect()
    }

    fn comment_of(repo: &str, pr: u64, body: &str) -> Write {
        Write { repo: policy(repo).unwrap(), what: What::Comment { pr, body: normalize(body) } }
    }

    fn parsed(s: &[&str]) -> Result<Write, String> {
        parse(&args(s), &mut std::io::empty())
    }

    #[test]
    fn a_body_differing_only_in_line_endings_or_trailing_whitespace_has_the_same_key() {
        let k = comment_of("bdelanghe/r", 7, "Hello\nworld").key();
        assert_eq!(k.len(), 64);
        assert_eq!(comment_of("bdelanghe/r", 7, "Hello\r\nworld  \r\n\r\n").key(), k);
        assert_eq!(comment_of("BDelanghe/R", 7, "Hello\rworld\n").key(), k, "the repository is lowercased");
        assert_ne!(comment_of("bdelanghe/r", 7, "Hello\nworld!").key(), k, "an edited body is a new write");
        assert_ne!(comment_of("bdelanghe/r", 8, "Hello\nworld").key(), k);
        assert_ne!(comment_of("bdelanghe/s", 7, "Hello\nworld").key(), k);
        assert_ne!(comment_of("bdelanghe/r", 7, "  Hello\nworld").key(), k, "leading whitespace is the body's own");
    }

    #[test]
    fn the_key_is_the_sha256_of_the_verb_repository_target_and_payload_as_one_json_array() {
        let w = comment_of("bdelanghe/r", 7, "hi");
        assert_eq!(w.key_input().to_string(), r#"["comment","bdelanghe/r",7,"hi"]"#);
        assert_eq!(w.key(), cake_core::pins::sha256(r#"["comment","bdelanghe/r",7,"hi"]"#));
        let d = parsed(&["gh", "write", "draft-pr", "--github-repo", "bdelanghe/r", "--head", "wip/x", "--title", " T ", "--body-file", "/dev/null"]);
        // an empty body is refused, so the input is checked on a Write made here
        assert!(d.unwrap_err().contains("empty"));
        let d = Write {
            repo: "bdelanghe/r".into(),
            what: What::DraftPr { head: "wip/x".into(), base: None, title: "T".into(), body: "b".into() },
        };
        assert_eq!(d.key_input().to_string(), r#"["draft-pr","bdelanghe/r","wip/x","T",""]"#);
        let other_body = Write { what: What::DraftPr { head: "wip/x".into(), base: None, title: "T".into(), body: "c".into() }, ..d.clone() };
        assert_eq!(other_body.key(), d.key(), "a draft pull request is keyed by head, title and base");
        let based = Write { what: What::DraftPr { head: "wip/x".into(), base: Some("main".into()), title: "T".into(), body: "b".into() }, ..d.clone() };
        assert_ne!(based.key(), d.key());
    }

    #[test]
    fn labels_are_keyed_as_sorted_sets() {
        let a = parsed(&["gh", "write", "labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--add", "b", "--add", "a", "--add", "b", "--remove", "z"]).unwrap();
        let b = parsed(&["gh", "write", "labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--remove", "z", "--add", "a", "--add", "b"]).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.what, What::Labels { pr: 7, add: vec!["a".into(), "b".into()], remove: vec!["z".into()] });
        assert_eq!(a.key(), b.key());
        let swapped = parsed(&["gh", "write", "labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--add", "z", "--remove", "a", "--remove", "b"]).unwrap();
        assert_ne!(swapped.key(), a.key(), "adding is not removing");
        let e = parsed(&["gh", "write", "labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--add", "a", "--remove", "a"]).unwrap_err();
        assert!(e.contains("both added and removed"), "{e}");
        let e = parsed(&["gh", "write", "labels", "--github-repo", "bdelanghe/r", "--pr", "7"]).unwrap_err();
        assert!(e.contains("--add L or --remove L"), "{e}");
        let e = parsed(&["gh", "write", "labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--add", "a\nb"]).unwrap_err();
        assert!(e.contains("not a label name"), "{e}");
    }

    #[test]
    fn only_the_compiled_owners_are_written_for_and_never_empathic() {
        assert_eq!(policy("BDelanghe/Cake").unwrap(), "bdelanghe/cake");
        for r in ["empathic/toolpath", "Empathic/Clax", "EMPATHIC/x"] {
            let e = policy(r).unwrap_err();
            assert!(e.contains("Empathic repository"), "{r}: {e}");
        }
        let e = policy("someone/r").unwrap_err();
        assert!(e.contains("someone is not an owner") && e.contains("only bdelanghe"), "{e}");
        for r in ["bdelanghe", "bdelanghe/r/x", "https://github.com/bdelanghe/r", "bdelanghe/r?x", "bdelanghe-/r"] {
            assert!(policy(r).unwrap_err().starts_with("--github-repo"), "{r}");
        }
    }

    #[test]
    fn branch_names_are_checked() {
        for ok in ["wip/x", "gh/write", "a.b", "feature/x-1_2", "café"] {
            assert!(valid_branch(ok), "{ok}");
        }
        for bad in [
            "", "-x", "/x", "x/", "x.", "a..b", "a//b", "a@{b", "@", "a b", "a~b", "a^b", "a:b", "a?b",
            "a*b", "a[b", "a\\b", ".x", "a/.x", "x.lock", "a.lock/b", "a\tb", "a\u{7f}b",
        ] {
            assert!(!valid_branch(bad), "{bad:?}");
        }
        assert!(!valid_branch(&"x".repeat(256)));
        let e = parsed(&["gh", "write", "draft-pr", "--github-repo", "bdelanghe/r", "--head", "a..b", "--title", "T", "--body-file", "/dev/null"]).unwrap_err();
        assert!(e.contains("--head \"a..b\" is not a branch name"), "{e}");
        let e = parsed(&["gh", "write", "draft-pr", "--github-repo", "bdelanghe/r", "--head", "x", "--base", "a b", "--title", "T", "--body-file", "/dev/null"]).unwrap_err();
        assert!(e.contains("--base"), "{e}");
    }

    #[test]
    fn a_title_is_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("b.md");
        std::fs::write(&f, "body").unwrap();
        let f = f.to_str().unwrap();
        let ok = parsed(&["gh", "write", "draft-pr", "--github-repo", "bdelanghe/r", "--head", "x", "--title", "  T  ", "--body-file", f]).unwrap();
        assert!(matches!(ok.what, What::DraftPr { ref title, .. } if title == "T"));
        let long = "t".repeat(257);
        for t in ["a\nb", "a\rb", "   ", long.as_str()] {
            let e = parsed(&["gh", "write", "draft-pr", "--github-repo", "bdelanghe/r", "--head", "x", "--title", t, "--body-file", f]).unwrap_err();
            assert!(e.contains("one line"), "{t:?}: {e}");
        }
    }

    #[test]
    fn the_body_is_capped_with_its_marker() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("b.md");
        let fits = MAX_BODY - comment_body("", &"0".repeat(64)).len();
        std::fs::write(&f, "a".repeat(fits)).unwrap();
        let a = ["gh", "write", "comment", "--github-repo", "bdelanghe/r", "--pr", "7", "--body-file", f.to_str().unwrap()];
        let w = parsed(&a).unwrap();
        assert_eq!(comment_body(match &w.what { What::Comment { body, .. } => body, _ => unreachable!() }, &w.key()).len(), MAX_BODY);
        std::fs::write(&f, "a".repeat(fits + 1)).unwrap();
        let e = parsed(&a).unwrap_err();
        assert!(e.contains(&format!("at most {MAX_BODY}")), "{e}");
    }

    #[test]
    fn a_comment_body_comes_from_one_place() {
        let a = args(&["gh", "write", "comment", "--github-repo", "bdelanghe/r", "--pr", "7", "--body-stdin"]);
        let w = parse(&a, &mut "hi there \r\n".as_bytes()).unwrap();
        assert_eq!(w.what, What::Comment { pr: 7, body: "hi there".into() });
        let mut both = a.clone();
        both.extend(args(&["--body-file", "x"]));
        assert!(parse(&both, &mut "hi".as_bytes()).unwrap_err().contains("not both"));
        let none = args(&["gh", "write", "comment", "--github-repo", "bdelanghe/r", "--pr", "7"]);
        assert!(parse(&none, &mut "hi".as_bytes()).unwrap_err().contains("is needed"));
        assert!(parse(&a, &mut " \n".as_bytes()).unwrap_err().contains("empty"));
        let twice = args(&["gh", "write", "comment", "--github-repo", "bdelanghe/r", "--pr", "7", "--pr", "8", "--body-stdin"]);
        assert!(parse(&twice, &mut "hi".as_bytes()).unwrap_err().contains("more than once"));
        let bare = args(&["gh", "write", "comment", "--github-repo", "bdelanghe/r", "--body-stdin", "--pr"]);
        assert!(parse(&bare, &mut "hi".as_bytes()).unwrap_err().contains("--pr is given without a value"));
        let zero = args(&["gh", "write", "comment", "--github-repo", "bdelanghe/r", "--pr", "0", "--body-stdin"]);
        assert!(parse(&zero, &mut "hi".as_bytes()).unwrap_err().contains("pull request number"));
    }

    #[test]
    fn there_is_no_merge_ready_or_close() {
        for v in ["merge", "ready", "review", "close", "push", "call", ""] {
            let e = parsed(&["gh", "write", v, "--github-repo", "bdelanghe/r"]).unwrap_err();
            assert!(e.starts_with("usage: cake gh write comment"), "{v}: {e}");
        }
    }

    #[test]
    fn the_marker_is_the_comments_last_line() {
        let b = comment_body("hi\nthere", "abc");
        assert_eq!(b, "hi\nthere\n\n<!-- cake-write:abc -->");
        assert_eq!(b.lines().last(), Some(marker("abc").as_str()));
    }

    #[test]
    fn a_label_is_one_encoded_path_segment() {
        assert_eq!(segment("needs review"), "needs%20review");
        assert_eq!(segment("x/y"), "x%2Fy");
        assert_eq!(segment("a-b.c_d~e"), "a-b.c_d~e");
        assert_eq!(segment("é?#%"), "%C3%A9%3F%23%25");
    }

    #[test]
    fn the_ledger_keeps_each_keys_last_line_and_skips_one_cut_short() {
        let text = "{\"key\":\"a\",\"state\":\"sending\"}\n{\"key\":\"b\",\"state\":\"sending\"}\n{\"key\":\"a\",\"state\":\"done\",\"url\":\"u\"}\n{\"key\":\"b\",\"sta";
        let m = fold(text);
        assert_eq!(m["a"]["state"], "done");
        assert_eq!(m["b"]["state"], "sending");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cake/gh-writes.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        {
            let mut l = Ledger::open(&path).unwrap();
            assert_eq!(l.state("a"), Some("done"));
            assert_eq!(l.done("a").unwrap()["url"], "u");
            assert_eq!(l.state("b"), Some("sending"));
            assert!(l.done("b").is_none() && l.state("c").is_none());
            l.append(&json!({"key": "b", "state": "done"})).unwrap();
        }
        // the cut line stays cut; the new one starts a line of its own
        let again = Ledger::open(&path).unwrap();
        assert_eq!(again.state("b"), Some("done"));
        assert!(std::fs::read_to_string(&path).unwrap().ends_with("\"sta\n{\"key\":\"b\",\"state\":\"done\"}\n"));
    }

    #[test]
    fn a_ledger_line_never_holds_the_body() {
        let w = comment_of("bdelanghe/r", 7, "secret words");
        let l = w.line("k", NOW, "done", json!({"url": "u", "id": 1}));
        assert_eq!(l, json!({"ts": NOW, "key": "k", "state": "done", "verb": "comment", "repo": "bdelanghe/r", "number": 7, "url": "u", "id": 1}));
        assert!(!l.to_string().contains("secret"));
    }

    fn pools(rest: u64, graphql: u64) -> Vec<Pool> {
        vec![
            Pool { name: "rest".into(), limit: 5000, remaining: rest, reset: 1_797_002_411 },
            Pool { name: "graphql".into(), limit: 5000, remaining: graphql, reset: 1_797_002_448 },
        ]
    }

    #[test]
    fn a_write_spends_from_the_rest_pool_and_a_draft_pr_from_graphql_too() {
        let c = comment_of("bdelanghe/r", 7, "hi");
        assert!(may_write(&pools(1501, 0), Caller::Background, NOW, c.pools()).is_ok());
        let why = may_write(&pools(1500, 5000), Caller::Background, NOW, c.pools()).unwrap_err();
        assert!(why.starts_with("the shared GitHub budget is spent: wait: rest 1500 of 5000 left"), "{why}");
        assert!(why.ends_with("; nothing was sent"), "{why}");
        assert!(may_write(&pools(1500, 5000), Caller::KeyRun, NOW, c.pools()).is_ok());
        let d = Write { repo: "bdelanghe/r".into(), what: What::DraftPr { head: "x".into(), base: None, title: "T".into(), body: "b".into() } };
        let why = may_write(&pools(5000, 1500), Caller::Background, NOW, d.pools()).unwrap_err();
        assert!(why.contains("graphql 1500 of 5000 left"), "{why}");
        assert!(may_write(&pools(5000, 1500)[..1], Caller::KeyRun, NOW, d.pools()).unwrap_err().contains("no graphql pool"));
    }

    #[test]
    fn labels_print_what_was_added_and_removed() {
        let rec = json!({"verb": "labels", "repo": "bdelanghe/r", "number": 7, "added": ["a", "b c"], "removed": ["x/y"]});
        assert_eq!(shown(&rec), "bdelanghe/r#7 labels: +a +b c -x/y");
        assert_eq!(shown(&json!({"verb": "comment", "url": "u"})), "u");
    }
}
