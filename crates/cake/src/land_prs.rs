//! `cake land --queue <file.toml>` / `cake land --github-repo o/r --prs 1,2,3`: land ordinary
//! pull requests, in the order given, on a trunk that requires signed commits and squash merges.
//!
//! These pull requests are not slices of a plan: their commits were written by sessions and are
//! unsigned on purpose. Landing one is: put its change on the trunk as ONE commit, signed by the
//! user's own git signing key, push that commit to the pull request's branch with a lease, wait
//! for its checks, mark it ready, and ask GitHub for a squash merge of exactly that commit.
//!
//! What this never does: push to a trunk (every push is built by `cake_core::trunk`), send
//! `bypass_rules` or any admin flag, merge while a rule is not passing, pass git a key or a gpg
//! option (the signature is `git commit-tree -S` under the user's own configuration, and nothing
//! else signs), delete a branch, or touch the user's checkout (it works in its own bare clone,
//! `<state>/clone`).
//!
//! The decisions are plain functions over values (the queue, [`standing`], [`stacked_base`],
//! [`Watch`], [`mergeable`], the output lines); the effects (git, GitHub, the state directory)
//! are the methods of `Land`. Every sleep goes through one `Sleeper`.
//!
//! State, in `<state>` (default `$XDG_STATE_HOME/cake-land/<owner>-<name>`):
//! - `clone`: the bare clone, made once and fetched into after;
//! - `heads`: one line `<pr> <original head> <signed head>` per signature, appended and synced
//!   BEFORE the push. It is how a second run knows a head as its own signed commit, and how a
//!   pull request stacked on one that landed is merged against that one's original head;
//! - `land.jsonl`: one JSON line per event (signed, pushed, merged, stopped);
//! - `message-<pr>.txt`: the message of the last commit signed for that pull request.
//!
//! Two runs on one state directory at once are not locked out: the lease refuses the second
//! push and the merge names its head, so nothing is overwritten, but a signature is wasted.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use cake_core::trunk;
use cake_gh::land::Run;

pub const LANDED: &str = "landed";
pub const ALREADY_LANDED: &str = "already-landed";
pub const WOULD_LAND: &str = "would-land";
pub const WOULD_SIGN: &str = "would-sign";
pub const SIGNED_WAITING: &str = "signed-waiting";
pub const CONFLICT: &str = "conflict";
pub const STOPPED: &str = "stopped";
pub const NOT_REACHED: &str = "not-reached";

const USAGE: &str = "usage: cake land --queue <file.toml> [--apply] [--one-at-a-time] [--json] [--state DIR] [--github gh]\n       cake land --github-repo owner/name --prs 218,219 [--apply] [--one-at-a-time] [--json] [--state DIR] [--github gh]";

// ---------------------------------------------------------------- the queue

/// The queue file, as written: unknown keys are refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueFile {
    repo: String,
    why: Option<String>,
    #[serde(default)]
    pr: Vec<QueuePr>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueuePr {
    number: u64,
    why: Option<String>,
}

/// One pull request of the queue.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub number: u64,
    pub why: Option<String>,
}

/// What to land, in landing order.
#[derive(Debug, Clone, PartialEq)]
pub struct Queue {
    /// `owner/name`, lowercased
    pub repo: String,
    pub why: Option<String>,
    pub prs: Vec<Entry>,
}

/// A `why` is one line; an empty one is none.
fn one_line(of: &str, why: Option<String>) -> Result<Option<String>> {
    match why.map(|w| w.trim().to_string()) {
        Some(w) if w.contains('\n') || w.contains('\r') => {
            bail!("{of}: its why is more than one line; nothing was done")
        }
        Some(w) if w.is_empty() => Ok(None),
        w => Ok(w),
    }
}

fn queue_of(repo: &str, why: Option<String>, prs: Vec<Entry>) -> Result<Queue> {
    let repo = cake_sign::repo_name(repo)?;
    if prs.is_empty() {
        bail!("the queue names no pull request; nothing was done");
    }
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for e in prs {
        if e.number == 0 {
            bail!("0 is not a pull request's number; nothing was done");
        }
        if !seen.insert(e.number) {
            bail!(
                "pull request {} is in the queue twice; nothing was done",
                e.number
            );
        }
        let why = one_line(&format!("pull request {}", e.number), e.why)?;
        out.push(Entry {
            number: e.number,
            why,
        });
    }
    Ok(Queue {
        repo,
        why: one_line("the queue", why)?,
        prs: out,
    })
}

/// The queue a `--queue` file declares: `repo`, an optional `why`, and `[[pr]]` tables of
/// `number` and an optional `why`, in landing order.
pub fn parse_queue(text: &str) -> Result<Queue> {
    let f: QueueFile = toml::from_str(text)
        .map_err(|e| anyhow::anyhow!("not a landing queue: {e}; nothing was done"))?;
    let prs = f
        .pr
        .into_iter()
        .map(|p| Entry {
            number: p.number,
            why: p.why,
        })
        .collect();
    queue_of(&f.repo, f.why, prs)
}

/// The queue `--github-repo o/r --prs 1,2,3` names: the same thing without the whys.
pub fn parse_prs(repo: &str, list: &str) -> Result<Queue> {
    let mut prs = vec![];
    for word in list.split(',') {
        let w = word.trim();
        let number: u64 = w.parse().map_err(|_| {
            anyhow::anyhow!(
                "--prs takes pull request numbers separated by commas, and `{w}` is not one; nothing was done"
            )
        })?;
        prs.push(Entry { number, why: None });
    }
    queue_of(repo, None, prs)
}

// ---------------------------------------------------------------- what GitHub says of a pull request

/// What `GET /repos/{repo}/pulls/{n}` says, as far as a landing reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// `open` or `closed`
    pub state: String,
    pub merged: bool,
    pub title: String,
    /// the head branch
    pub branch: String,
    /// the head commit
    pub head: String,
    /// the base branch
    pub base: String,
    pub draft: bool,
    pub node_id: String,
    /// GitHub's `mergeable_state` (clean, has_hooks, unstable, dirty, blocked, behind, unknown, …)
    pub merge_state: String,
    /// the head branch is in the repository itself, not in a fork
    pub same_repo: bool,
}

pub fn view_of(repo: &str, n: u64, v: &Value) -> Result<View> {
    let text = |x: &Value| x.as_str().unwrap_or("").to_string();
    let view = View {
        state: text(&v["state"]),
        merged: v["merged"] == true || !v["merged_at"].is_null(),
        title: text(&v["title"]),
        branch: text(&v["head"]["ref"]),
        head: text(&v["head"]["sha"]),
        base: text(&v["base"]["ref"]),
        draft: v["draft"] == true,
        node_id: text(&v["node_id"]),
        merge_state: text(&v["mergeable_state"]),
        same_repo: v["head"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|f| f.eq_ignore_ascii_case(repo)),
    };
    if view.state.is_empty() || view.branch.is_empty() || !trunk::is_commit_id(&view.head) {
        bail!("GitHub's answer for pull request {n} names no state, no branch or no head commit");
    }
    Ok(view)
}

// ---------------------------------------------------------------- the heads record

/// One signature this state directory made: the pull request, the head it had, the signed commit
/// that replaced it.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub pr: u64,
    pub original: String,
    pub signed: String,
}

/// The lines of `<state>/heads`.
pub fn parse_heads(text: &str) -> Result<Vec<Record>> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.len(), w.first().and_then(|n| n.parse::<u64>().ok())) {
            (3, Some(pr)) if trunk::is_commit_id(w[1]) && trunk::is_commit_id(w[2]) => {
                out.push(Record {
                    pr,
                    original: w[1].to_string(),
                    signed: w[2].to_string(),
                })
            }
            _ => bail!(
                "line {} of the heads record is not `<pr> <original head> <signed head>`; nothing was done",
                i + 1
            ),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- decisions

/// What is known of a head that might already be this landing's own signed commit.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Facts {
    /// this state directory recorded it as the signed head of this pull request
    pub recorded: bool,
    /// how many parents it has
    pub parents: usize,
    /// its one parent is the trunk's tip or an ancestor of it
    pub parent_on_trunk: bool,
    /// its one parent is the trunk's tip
    pub parent_is_tip: bool,
    /// merged into the trunk against its parent, it is clean and changes something
    pub merges_clean: bool,
    /// GitHub says the commit is verified
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Standing {
    /// signed and current: no new signature
    Current,
    /// it is this landing's own signed commit and still fits, but GitHub does not show it as
    /// verified: a new signature by the same key would fare no better
    Unverified,
    /// anything else: one commit is built and signed
    NotCurrent,
}

/// Is a head already "signed and current"? `strict`: the trunk's rules ask for a branch that is
/// up to date, so only a commit whose parent is the trunk's tip is current.
pub fn standing(f: &Facts, strict: bool) -> Standing {
    if !f.recorded
        || f.parents != 1
        || !f.parent_on_trunk
        || (strict && !f.parent_is_tip)
        || !f.merges_clean
    {
        return Standing::NotCurrent;
    }
    if f.verified {
        Standing::Current
    } else {
        Standing::Unverified
    }
}

/// The pull request a head stands on, and that one's original head: among the recorded original
/// heads of OTHER pull requests that the head contains (`contains`), the newest by commit count
/// (`count`). `None`: it stands on the trunk alone.
pub fn stacked_base(
    heads: &[(u64, String)],
    pr: u64,
    contains: &mut dyn FnMut(&str) -> bool,
    count: &mut dyn FnMut(&str) -> u64,
) -> Option<(u64, String)> {
    let mut best: Option<(u64, u64, String)> = None;
    for (n, h) in heads {
        if *n == pr || !contains(h) {
            continue;
        }
        let c = count(h);
        if best.as_ref().is_none_or(|b| c > b.0) {
            best = Some((c, *n, h.clone()));
        }
    }
    best.map(|(_, n, h)| (n, h))
}

/// One reading of a commit's check runs (the newest run of each name), judged.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// calm on two readings in a row: every required check reported, nothing queued or running
    Passed(String),
    Wait,
    Failed(String),
}

/// The wait for the checks of one commit, as a count of readings 20 seconds apart.
#[derive(Debug, Default)]
pub struct Watch {
    readings: u32,
    cancelled: u32,
    calm: u32,
}

/// Readings before the wait gives up: 30 minutes, 20 seconds apart.
const CHECK_READINGS: u32 = 90;
/// Readings a cancelled run has to be replaced in: 2 minutes.
const CANCELLED_READINGS: u32 = 6;

fn or_none(names: &[&str]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(" ")
    }
}

impl Watch {
    /// Judge one reading. `runs` is the newest run of each check name (`cake_gh::land::runs`);
    /// `required` the checks the trunk's rules require.
    pub fn read(&mut self, runs: &[Run], required: &[String]) -> Reading {
        let missing: Vec<&str> = required
            .iter()
            .filter(|r| !runs.iter().any(|x| x.name == **r))
            .map(String::as_str)
            .collect();
        let pending: Vec<&str> = runs
            .iter()
            .filter(|r| r.status != "completed")
            .map(|r| r.name.as_str())
            .collect();
        let bad: Vec<String> = runs
            .iter()
            .filter(|r| {
                r.status == "completed"
                    && !matches!(
                        r.conclusion.as_str(),
                        "success" | "skipped" | "neutral" | "cancelled"
                    )
            })
            .map(|r| format!("{}={}", r.name, r.conclusion))
            .collect();
        if !bad.is_empty() {
            return Reading::Failed(format!("a check failed: {}", bad.join(" ")));
        }
        // a cancelled run is usually one GitHub replaced (the pull request was re-pointed or
        // marked ready): its replacement gets two minutes to show up
        let gone: Vec<&str> = runs
            .iter()
            .filter(|r| r.conclusion == "cancelled")
            .map(|r| r.name.as_str())
            .collect();
        if gone.is_empty() {
            self.cancelled = 0;
        } else {
            self.cancelled += 1;
            if self.cancelled > CANCELLED_READINGS {
                return Reading::Failed(format!(
                    "a check was cancelled and not run again: {}",
                    gone.join(" ")
                ));
            }
        }
        if missing.is_empty() && pending.is_empty() && gone.is_empty() {
            self.calm += 1;
            if self.calm >= 2 {
                let green: Vec<&str> = runs
                    .iter()
                    .filter(|r| r.conclusion == "success")
                    .map(|r| r.name.as_str())
                    .collect();
                return Reading::Passed(format!(
                    "all {} checks passed or were skipped ({})",
                    runs.len(),
                    green.join(", ")
                ));
            }
        } else {
            self.calm = 0;
        }
        self.readings += 1;
        if self.readings > CHECK_READINGS {
            return Reading::Failed(format!(
                "its checks did not finish in 30 minutes (not reported: {}; still running: {})",
                or_none(&missing),
                or_none(&pending)
            ));
        }
        Reading::Wait
    }
}

/// Wait until every check of one commit has passed: `read` gives the newest run of each name,
/// `sleep` waits that many seconds. `Ok` with a summary, or `Err` with why the landing stops.
pub fn wait_checks(
    read: &mut dyn FnMut() -> Vec<Run>,
    required: &[String],
    sleep: &mut dyn FnMut(u64),
) -> std::result::Result<String, String> {
    let mut watch = Watch::default();
    loop {
        match watch.read(&read(), required) {
            Reading::Passed(s) => return Ok(s),
            Reading::Failed(s) => return Err(s),
            Reading::Wait => sleep(20),
        }
    }
}

/// GitHub's own word on whether a pull request can merge.
#[derive(Debug, Clone, PartialEq)]
pub enum Mergeable {
    Yes,
    Conflict,
    NotYet(String),
}

/// `merge_state` is GitHub's `mergeable_state`; `head_is_signed`: the head GitHub shows is the
/// commit this landing signed.
pub fn mergeable(merge_state: &str, head_is_signed: bool) -> Mergeable {
    if !head_is_signed {
        return Mergeable::NotYet("its head on GitHub is not the signed commit".to_string());
    }
    match merge_state.to_ascii_lowercase().as_str() {
        "clean" | "has_hooks" | "unstable" => Mergeable::Yes,
        "dirty" => Mergeable::Conflict,
        "" => Mergeable::NotYet("GitHub has not said whether it can merge".to_string()),
        s => Mergeable::NotYet(format!("GitHub still says {s}")),
    }
}

/// The one merge call: a squash of exactly the signed head. Nothing else is ever in it.
pub fn merge_body(signed_head: &str) -> Value {
    json!({ "merge_method": "squash", "sha": signed_head })
}

/// `2 files, +5 -3` from git's `--shortstat` line.
pub fn stat_words(shortstat: &str) -> String {
    let (mut files, mut plus, mut minus) = (0u64, 0u64, 0u64);
    for part in shortstat.split(',') {
        let n: u64 = part
            .split_whitespace()
            .next()
            .and_then(|w| w.parse().ok())
            .unwrap_or(0);
        if part.contains("file") {
            files = n;
        } else if part.contains("insertion") {
            plus = n;
        } else if part.contains("deletion") {
            minus = n;
        }
    }
    format!(
        "{files} file{}, +{plus} -{minus}",
        if files == 1 { "" } else { "s" }
    )
}

/// The signed commit's message: `<title> (#<n>)`, a blank line, then the bullets.
pub fn message(title: &str, n: u64, bullets: &str) -> String {
    let mut m = format!("{title} (#{n})\n");
    let b = bullets.trim();
    if !b.is_empty() {
        m.push('\n');
        m.push_str(b);
        m.push('\n');
    }
    m
}

/// Whether a raw commit (`git cat-file commit`) carries a signature header.
pub fn has_signature(raw: &str) -> bool {
    raw.lines()
        .take_while(|l| !l.is_empty())
        .any(|l| l.starts_with("gpgsig ") || l.starts_with("gpgsig-sha256 "))
}

/// What `git merge-tree --write-tree --name-only --no-messages` said.
#[derive(Debug, Clone, PartialEq)]
pub enum Merged {
    /// the merged tree
    Clean(String),
    /// the files in conflict
    Conflict(Vec<String>),
}

/// From git's exit code and output: 0 and a tree is clean, 1 is a conflict (the tree, then the
/// files); anything else is not an answer.
pub fn merged_of(code: Option<i32>, stdout: &str) -> Option<Merged> {
    let mut lines = stdout.lines();
    let tree = lines.next().unwrap_or("").trim().to_string();
    match code {
        Some(0) if trunk::is_commit_id(&tree) => Some(Merged::Clean(tree)),
        Some(1) => Some(Merged::Conflict(
            lines
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect(),
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------- what is printed

/// One pull request of the run: a line of text, or an element of `--json`'s `prs`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outcome {
    pub number: u64,
    pub why: Option<String>,
    pub title: String,
    pub branch: String,
    /// the head GitHub had when this run first read it
    pub head: String,
    pub state: String,
    pub detail: String,
    pub signed_head: Option<String>,
    pub stacked_on: Option<u64>,
}

impl Outcome {
    fn new(e: &Entry) -> Outcome {
        Outcome {
            number: e.number,
            why: e.why.clone(),
            title: String::new(),
            branch: String::new(),
            head: String::new(),
            state: String::new(),
            detail: String::new(),
            signed_head: None,
            stacked_on: None,
        }
    }

    fn fill(&mut self, v: &View) {
        self.title = v.title.clone();
        self.branch = v.branch.clone();
        self.head = v.head.clone();
    }

    /// Result first, for a screen reader: `would sign: 218 <why, else the title> (2 files, +5 -3)`;
    /// a stop or a conflict gives its reason in place of the name.
    pub fn line(&self) -> String {
        let label = self.state.replace('-', " ");
        let mut s = format!("{label}: {}", self.number);
        if matches!(self.state.as_str(), STOPPED | CONFLICT) {
            if !self.detail.is_empty() {
                s.push(' ');
                s.push_str(&self.detail);
            }
            return s;
        }
        let name = match &self.why {
            Some(w) => w.as_str(),
            None => self.title.as_str(),
        };
        if !name.is_empty() {
            s.push(' ');
            s.push_str(name);
        }
        if !self.detail.is_empty() {
            s.push_str(&format!(" ({})", self.detail));
        }
        s
    }
}

/// `--json`: one object.
#[derive(Debug, Serialize)]
pub struct Report {
    pub repo: String,
    pub trunk: String,
    pub why: Option<String>,
    pub apply: bool,
    pub prs: Vec<Outcome>,
}

impl Report {
    /// Whether the run did all it was asked: every pull request landed (`--apply`), or would.
    pub fn ok(&self) -> bool {
        self.prs.iter().all(|o| {
            if self.apply {
                matches!(o.state.as_str(), LANDED | ALREADY_LANDED)
            } else {
                matches!(o.state.as_str(), WOULD_LAND | WOULD_SIGN | ALREADY_LANDED)
            }
        })
    }
}

// ---------------------------------------------------------------- effects: time, files

/// Every sleep of a landing. `CAKE_LAND_POLL_MS` (tests only) replaces each sleep's length with
/// that many milliseconds, so a test does not wait 20 seconds between two readings.
struct Sleeper(Option<u64>);

impl Sleeper {
    fn from_env() -> Sleeper {
        Sleeper(
            std::env::var("CAKE_LAND_POLL_MS")
                .ok()
                .and_then(|v| v.parse().ok()),
        )
    }

    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_millis(
            self.0.unwrap_or(secs * 1000),
        ));
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` of unix seconds.
fn utc(unix: u64) -> String {
    let s = unix % 86400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        cake_gh::shop::iso_day(unix),
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Append one line of text to `file`; it is on disk (synced) when this returns Ok.
fn append_text(file: &Path, line: &str) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    f.write_all(format!("{line}\n").as_bytes())?;
    f.sync_all()?;
    Ok(())
}

fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// `--state`'s default: `$XDG_STATE_HOME` (else `$HOME/.local/state`), then
/// `cake-land/<owner>-<name>`.
fn default_state(repo: &str) -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => match std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            Some(h) => PathBuf::from(h).join(".local/state"),
            None => bail!("neither XDG_STATE_HOME nor HOME is set: give --state <dir>"),
        },
    };
    Ok(base.join("cake-land").join(repo.replace('/', "-")))
}

// ---------------------------------------------------------------- effects: git, in the landing's own clone

/// Where the trunk's tip is kept in the clone.
const TRUNK_REF: &str = "refs/cake-land/trunk";

/// The landing's own bare clone.
struct Git(PathBuf);

impl Git {
    /// `<state>/clone`: made once (`git init --bare`, one remote), reused after. Only what a
    /// landing needs is ever fetched into it.
    fn open(state: &Path, url: &str) -> Result<Git> {
        let dir = state.join("clone");
        let g = Git(dir.clone());
        if dir.join("HEAD").exists() {
            let have = g.ok(&["remote", "get-url", "origin"])?;
            if have != url {
                bail!(
                    "{} is a clone of {have}, not of {url}: give another --state, or remove that directory; nothing was done",
                    dir.display()
                );
            }
        } else {
            std::fs::create_dir_all(&dir)?;
            g.ok(&["init", "-q", "--bare"])?;
            g.ok(&["remote", "add", "origin", url])?;
        }
        Ok(g)
    }

    fn raw(&self, a: &[&str]) -> Result<std::process::Output> {
        Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(a)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("run git {}", a.join(" ")))
    }

    fn ok(&self, a: &[&str]) -> Result<String> {
        let o = self.raw(a)?;
        if !o.status.success() {
            bail!(
                "git {}: {}",
                a.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    fn has(&self, sha: &str) -> bool {
        self.raw(&["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .is_ok_and(|o| o.status.success())
    }

    /// Fetch the trunk's tip; the commit it is at now.
    fn fetch_trunk(&self, trunk: &str) -> Result<String> {
        self.ok(&[
            "fetch",
            "-q",
            "--no-tags",
            "origin",
            &format!("+refs/heads/{trunk}:{TRUNK_REF}"),
        ])?;
        self.ok(&["rev-parse", "--verify", "-q", &format!("{TRUNK_REF}^{{commit}}")])
    }

    /// Have one commit in the clone, by its id, and keep it (a ref of its own, so no gc drops it).
    fn fetch_commit(&self, sha: &str) -> Result<()> {
        if !trunk::is_commit_id(sha) {
            bail!("`{sha}` is not a full commit id");
        }
        if !self.has(sha) {
            self.ok(&["fetch", "-q", "--no-tags", "origin", sha])?;
        }
        self.keep("seen", sha)
    }

    fn keep(&self, kind: &str, sha: &str) -> Result<()> {
        self.ok(&["update-ref", &format!("refs/cake-land/{kind}/{sha}"), sha])
            .map(|_| ())
    }

    fn parents(&self, sha: &str) -> Result<Vec<String>> {
        let line = self.ok(&["rev-list", "--parents", "-n", "1", sha])?;
        Ok(line.split_whitespace().skip(1).map(String::from).collect())
    }

    fn is_ancestor(&self, a: &str, b: &str) -> Result<bool> {
        let o = self.raw(&["merge-base", "--is-ancestor", a, b])?;
        match o.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => bail!(
                "git merge-base --is-ancestor {a} {b}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
        }
    }

    fn tree_of(&self, commit: &str) -> Result<String> {
        self.ok(&["rev-parse", "--verify", "-q", &format!("{commit}^{{tree}}")])
    }

    /// The tree of `theirs` merged into `ours` against `base`, or the files in conflict.
    fn merge_tree(&self, base: &str, ours: &str, theirs: &str) -> Result<Merged> {
        let o = self.raw(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            &format!("--merge-base={base}"),
            ours,
            theirs,
        ])?;
        merged_of(o.status.code(), &String::from_utf8_lossy(&o.stdout)).ok_or_else(|| {
            anyhow::anyhow!(
                "git merge-tree of {} into {}: {}",
                short(theirs),
                short(ours),
                String::from_utf8_lossy(&o.stderr).trim()
            )
        })
    }

    /// A commit of `tree` on `parent` that stands for a landing in the simulation: local only,
    /// never sent, with an identity of its own so it needs none of the user's. It is not signed
    /// (git commit-tree signs only when told to with -S).
    fn pretend(&self, tree: &str, parent: &str) -> Result<String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args([
                "commit-tree",
                "-p",
                parent,
                "-m",
                "cake land: a simulated landing (local only, never sent)",
                tree,
            ])
            .env("GIT_AUTHOR_NAME", "cake land")
            .env("GIT_AUTHOR_EMAIL", "cake-land@localhost")
            .env("GIT_COMMITTER_NAME", "cake land")
            .env("GIT_COMMITTER_EMAIL", "cake-land@localhost")
            .stdin(Stdio::null())
            .output()
            .context("run git commit-tree")?;
        let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !o.status.success() || !trunk::is_commit_id(&sha) {
            bail!(
                "git commit-tree (a simulated landing): {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        Ok(sha)
    }

    /// THE signature: `git commit-tree -S` of `tree` on `parent`, under the user's own git
    /// configuration. No key and no option is passed, so the key, the format and the program are
    /// the user's, and so is the touch. git's prompts go to the terminal (stdin and stderr are
    /// the caller's). An error unless git made a commit that carries a signature.
    fn sign(&self, tree: &str, parent: &str, message_file: &Path) -> Result<String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(["commit-tree", "-S", "-p", parent, "-F"])
            .arg(message_file)
            .arg(tree)
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit())
            .output()
            .context("run git commit-tree -S")?;
        let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !o.status.success() || !trunk::is_commit_id(&sha) {
            bail!("git made no signed commit");
        }
        if !has_signature(&self.ok(&["cat-file", "commit", &sha])?) {
            bail!("the commit git made carries no signature");
        }
        Ok(sha)
    }
}

// ---------------------------------------------------------------- effects: GitHub

struct Hub {
    /// `gh`, or a loopback fakehub
    base: String,
    repo: String,
}

impl Hub {
    fn send(&self, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
        cake_gh::client::send(
            &self.base,
            &cake_gh::Request {
                method: method.to_string(),
                path,
                body,
                slice: None,
            },
        )
    }

    fn get(&self, path: &str) -> Result<Value> {
        let (st, v) = self.send("GET", path.to_string(), Value::Null)?;
        if st >= 300 {
            bail!("GET {path} -> {st}: {v}");
        }
        Ok(v)
    }

    fn view(&self, n: u64) -> Result<View> {
        let v = self.get(&format!("/repos/{}/pulls/{n}", self.repo))?;
        view_of(&self.repo, n, &v)
    }

    fn merged(&self, n: u64) -> Result<bool> {
        Ok(self.view(n)?.merged)
    }
}

/// GitHub's message in an error reply, else the reply.
fn said(v: &Value) -> String {
    match v["message"].as_str() {
        Some(m) => m.to_string(),
        None => v.to_string(),
    }
}

// ---------------------------------------------------------------- the landing

/// Why a pull request is not carried further.
#[derive(Debug)]
struct Stop {
    /// [`STOPPED`] or [`CONFLICT`]
    state: &'static str,
    detail: String,
    /// it happened while signing or sending, not while reading: no later pull request is tried
    acting: bool,
}

fn stopped(detail: impl Into<String>) -> Stop {
    Stop {
        state: STOPPED,
        detail: detail.into(),
        acting: false,
    }
}

fn acting(detail: impl Into<String>) -> Stop {
    Stop {
        state: STOPPED,
        detail: detail.into(),
        acting: true,
    }
}

impl From<anyhow::Error> for Stop {
    fn from(e: anyhow::Error) -> Stop {
        stopped(format!("{e:#}"))
    }
}

fn unverified(sha: &str, reason: &str) -> Stop {
    stopped(format!(
        "GitHub does not show the signed commit {} as verified ({reason}): is the signing key registered with the GitHub account? It is not merged, and the commit stays on its branch",
        short(sha)
    ))
}

/// One commit to sign: the pull request's change as a tree on a trunk.
#[derive(Debug, Clone)]
struct Built {
    tree: String,
    /// what the head was merged against
    base: String,
    stacked_on: Option<u64>,
    /// `2 files, +5 -3`
    stat: String,
}

/// What [`Land::stood`] found for a head.
struct Stood {
    standing: Standing,
    /// the head merged into the trunk against its parent, when that is clean
    tree: Option<String>,
    /// GitHub's reason, when the commit is not verified
    reason: String,
}

/// The first pass over the queue.
struct Survey {
    outcomes: Vec<Outcome>,
    /// signed and pushed in this run, ahead of the waiting: pull request -> signed head
    prepared: BTreeMap<u64, String>,
    /// a signature or a send failed: the run ends here
    acting_stop: bool,
}

struct Land {
    hub: Hub,
    git: Git,
    state: PathBuf,
    /// the repository's default branch, as GitHub says it
    trunk: String,
    /// what no push may reach (`cake_core::trunk::trunks`)
    trunks: Vec<String>,
    /// the checks the trunk's rules require
    required: Vec<String>,
    /// the rules ask for a branch that is up to date with the trunk
    strict: bool,
    records: Vec<Record>,
    /// (pull request, a head it had): the heads record's, and those this run has read
    heads: Vec<(u64, String)>,
    sleeper: Sleeper,
}

impl Land {
    fn audit(&self, pr: u64, event: &str, head: &str, signed: &str, detail: &str) -> Result<()> {
        crate::wip_push::append_line(
            &self.state.join("land.jsonl"),
            &json!({
                "time": utc(now()),
                "repo": self.hub.repo,
                "pr": pr,
                "event": event,
                "head": head,
                "signed_head": signed,
                "detail": detail,
            }),
        )
    }

    /// [`Land::audit`] for an event that already happened: a line that cannot be written is said,
    /// and changes nothing.
    fn audit_after(&self, pr: u64, event: &str, head: &str, signed: &str, detail: &str) {
        if let Err(e) = self.audit(pr, event, head, signed, detail) {
            eprintln!("{pr}: the audit line for `{event}` was not written: {e:#}");
        }
    }

    fn note(&mut self, pr: u64, head: &str) {
        if !self.heads.iter().any(|(n, h)| *n == pr && h == head) {
            self.heads.push((pr, head.to_string()));
        }
    }

    /// Open, and its branch in this repository; else why not.
    fn landable(&self, view: &View) -> std::result::Result<(), Stop> {
        if view.state != "open" {
            return Err(stopped(format!("it is {}, not open", view.state)));
        }
        if !view.same_repo {
            return Err(stopped(format!(
                "its branch is not in {} (a fork?), and the signed commit is pushed only to a branch of the repository itself",
                self.hub.repo
            )));
        }
        Ok(())
    }

    /// GitHub's word on a commit's signature: (verified, its reason when not). Read up to three
    /// times, 5 seconds apart: a commit pushed a moment ago may not be known yet.
    fn verified(&self, sha: &str) -> (bool, String) {
        let mut reason = String::new();
        for i in 0..3 {
            if i > 0 {
                self.sleeper.sleep(5);
            }
            match self
                .hub
                .get(&format!("/repos/{}/commits/{sha}", self.hub.repo))
            {
                Ok(v) => {
                    let ver = &v["commit"]["verification"];
                    if ver["verified"] == true {
                        return (true, String::new());
                    }
                    reason = ver["reason"].as_str().unwrap_or("no reason given").to_string();
                }
                Err(e) => reason = format!("{e:#}"),
            }
        }
        (false, reason)
    }

    /// Step 3: is `head` already this landing's signed commit, and current on `onto`? A head
    /// this state directory did not record costs no read at all.
    fn stood(&self, n: u64, head: &str, onto: &str) -> Result<Stood> {
        let not = |reason: &str| Stood {
            standing: Standing::NotCurrent,
            tree: None,
            reason: reason.to_string(),
        };
        if !self.records.iter().any(|r| r.pr == n && r.signed == head) {
            return Ok(not(""));
        }
        let parents = self.git.parents(head)?;
        if parents.len() != 1 {
            return Ok(not(""));
        }
        let parent = &parents[0];
        let on_trunk = self.git.is_ancestor(parent, onto)?;
        let mut tree = None;
        if on_trunk
            && let Merged::Clean(t) = self.git.merge_tree(parent, onto, head)?
            && t != self.git.tree_of(onto)?
        {
            tree = Some(t);
        }
        let mut facts = Facts {
            recorded: true,
            parents: parents.len(),
            parent_on_trunk: on_trunk,
            parent_is_tip: parent == onto,
            merges_clean: tree.is_some(),
            verified: true,
        };
        // GitHub is asked only about a head everything else holds for
        if standing(&facts, self.strict) != Standing::Current {
            return Ok(not(""));
        }
        let (verified, reason) = self.verified(head);
        facts.verified = verified;
        Ok(Stood {
            standing: standing(&facts, self.strict),
            tree,
            reason,
        })
    }

    /// Step 4: the tree of ONE commit on `onto` that carries the change of `head`. `landed` says
    /// whether a pull request the head stands on has landed (for real, or in the simulation).
    fn build(
        &self,
        n: u64,
        head: &str,
        onto: &str,
        landed: &dyn Fn(u64) -> Result<bool>,
    ) -> std::result::Result<Built, Stop> {
        let trunk = &self.trunk;
        let mut base = self
            .git
            .ok(&["merge-base", onto, head])
            .map_err(|_| stopped(format!("it shares no history with {trunk}")))?;
        // The stacked rule: a head that contains the original head of another pull request is
        // merged against that head, not against the old trunk. That change is on the trunk as
        // one squashed commit, and a plain merge would see the same lines added twice. The base
        // branch's name cannot be trusted for this (GitHub re-points a stacked pull request when
        // its parent's branch goes), so the heads are recorded instead. An original head the
        // trunk itself contains is no such base.
        let stacked = stacked_base(
            &self.heads,
            n,
            &mut |h: &str| {
                (self.git.has(h) || self.git.fetch_commit(h).is_ok())
                    && self.git.is_ancestor(h, head).unwrap_or(false)
                    && !self.git.is_ancestor(h, onto).unwrap_or(true)
            },
            &mut |h: &str| {
                self.git
                    .ok(&["rev-list", "--count", h])
                    .ok()
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0)
            },
        );
        let mut stacked_on = None;
        if let Some((m, original)) = stacked {
            if !landed(m)? {
                return Err(stopped(format!(
                    "it stands on pull request {m}, which has not landed: land {m} first (put it earlier in the queue)"
                )));
            }
            base = original;
            stacked_on = Some(m);
        }
        let tree = match self.git.merge_tree(&base, onto, head)? {
            Merged::Clean(t) => t,
            Merged::Conflict(files) => {
                return Err(Stop {
                    state: CONFLICT,
                    detail: format!(
                        "it does not go onto {trunk} cleanly: {}",
                        files.join(", ")
                    ),
                    acting: false,
                });
            }
        };
        if tree == self.git.tree_of(onto)? {
            return Err(stopped(format!(
                "it has no change left against {trunk} (was it landed another way?)"
            )));
        }
        let stat = stat_words(&self.git.ok(&["diff", "--shortstat", onto, &tree])?);
        Ok(Built {
            tree,
            base,
            stacked_on,
            stat,
        })
    }

    /// The message of the commit to sign: the title and number, then one bullet per non-merge
    /// commit the head has that neither the trunk nor what it was merged against has, oldest
    /// first. A head that is this landing's own earlier signed commit keeps that commit's bullets.
    fn message_for(&self, n: u64, title: &str, head: &str, onto: &str, base: &str) -> Result<String> {
        let ours = self.records.iter().any(|r| r.pr == n && r.signed == head);
        let bullets = if ours {
            self.git.ok(&["log", "-1", "--format=%b", head])?
        } else {
            self.git.ok(&[
                "log",
                "--reverse",
                "--no-merges",
                "--format=- %s",
                head,
                "--not",
                onto,
                base,
            ])?
        };
        Ok(message(title, n, &bullets))
    }

    /// Step 5: sign ONE commit of `built.tree` on `onto`, record it, and push it to the pull
    /// request's branch with a lease on `head`. The signed commit.
    fn sign_and_push(
        &mut self,
        n: u64,
        view: &View,
        head: &str,
        onto: &str,
        built: &Built,
    ) -> std::result::Result<String, Stop> {
        // a branch the guard would refuse costs no signature
        trunk::refuse("cake land", &view.branch, &self.trunks)
            .map_err(|e| acting(format!("{e:#}")))?;
        let text = self
            .message_for(n, &view.title, head, onto, &built.base)
            .map_err(|e| acting(format!("{e:#}")))?;
        let file = self.state.join(format!("message-{n}.txt"));
        std::fs::write(&file, text)
            .map_err(|e| acting(format!("cannot write {}: {e}", file.display())))?;
        eprintln!("{n}: signing one commit (your own git signing key)");
        let signed = self.git.sign(&built.tree, onto, &file).map_err(|e| {
            acting(format!(
                "the commit was not signed ({e:#}); nothing was pushed"
            ))
        })?;
        // on disk before the push: a run that dies here knows the commit as its own
        self.git
            .keep("signed", &signed)
            .and_then(|()| {
                append_text(
                    &self.state.join("heads"),
                    &format!("{n} {head} {signed}"),
                )
            })
            .and_then(|()| self.audit(n, "signed", head, &signed, &built.stat))
            .map_err(|e| {
                acting(format!(
                    "the signed commit could not be recorded ({e:#}); nothing was pushed"
                ))
            })?;
        self.records.push(Record {
            pr: n,
            original: head.to_string(),
            signed: signed.clone(),
        });
        self.note(n, head);
        let args = trunk::commit_push_args(
            "cake land",
            &trunk::Push {
                remote: "origin",
                branch: &view.branch,
                lease: head,
                source: &signed,
            },
            &self.trunks,
        )
        .map_err(|e| acting(format!("{e:#}")))?;
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = self.git.raw(&argv).map_err(|e| acting(format!("{e:#}")))?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            // why it was refused is read from the remote, not from git's words: the lease was on
            // `head`, so a branch that is anywhere else by now (or gone) has moved
            let full = format!("refs/heads/{}", view.branch);
            let moved = self
                .git
                .ok(&["ls-remote", "origin", &full])
                .is_ok_and(|out| {
                    let at = out.lines().find_map(|l| {
                        let (sha, r) = l.split_once('\t')?;
                        (r == full).then_some(sha)
                    });
                    at != Some(head)
                });
            return Err(acting(if moved {
                "the branch moved since it was read; nothing was overwritten".to_string()
            } else {
                format!(
                    "the signed commit could not be sent to {} ({}); nothing was overwritten",
                    view.branch,
                    err.trim()
                )
            }));
        }
        self.audit_after(n, "pushed", head, &signed, &view.branch);
        eprintln!("{n}: sent {} to {}", short(&signed), view.branch);
        Ok(signed)
    }

    /// A pull request whose base is not the trunk is pointed at it.
    fn repoint(&self, n: u64, view: &View) -> std::result::Result<(), Stop> {
        if view.base == self.trunk {
            return Ok(());
        }
        let (st, v) = self
            .hub
            .send(
                "PATCH",
                format!("/repos/{}/pulls/{n}", self.hub.repo),
                json!({ "base": self.trunk }),
            )
            .map_err(|e| acting(format!("{e:#}")))?;
        if st >= 300 {
            return Err(acting(format!(
                "it could not be pointed at {} (HTTP {st}: {})",
                self.trunk,
                said(&v)
            )));
        }
        eprintln!("{n}: now based on {}", self.trunk);
        Ok(())
    }

    /// Step 6's wait: every check of exactly `sha`.
    fn wait_for_checks(&self, n: u64, sha: &str) -> std::result::Result<(), Stop> {
        eprintln!("{n}: waiting for the checks of {}", short(sha));
        let path = format!("/repos/{}/commits/{sha}/check-runs", self.hub.repo);
        let done = wait_checks(
            &mut || {
                // an unread list is an empty one: nothing has reported yet
                cake_gh::land::check_runs(&mut |p: &str| self.hub.get(p), &path)
                    .and_then(|v| cake_gh::land::runs(&v))
                    .unwrap_or_default()
            },
            &self.required,
            &mut |secs: u64| self.sleeper.sleep(secs),
        );
        match done {
            Ok(summary) => {
                eprintln!("{n}: {summary}");
                Ok(())
            }
            Err(why) => Err(stopped(format!(
                "{why}. It is not merged; the signed commit stays on its branch"
            ))),
        }
    }

    /// A draft is marked ready for review (GitHub's GraphQL mutation, as gh does).
    fn mark_ready(&self, n: u64, view: &View) -> std::result::Result<(), Stop> {
        let (st, v) = self.hub.send(
            "POST",
            "/graphql".to_string(),
            json!({
                "query": "mutation($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { isDraft } } }",
                "variables": { "id": view.node_id },
            }),
        )?;
        if st >= 300 || v.get("errors").is_some_and(|e| !e.is_null()) {
            return Err(stopped(format!(
                "it could not be marked ready (HTTP {st}: {v})"
            )));
        }
        eprintln!("{n}: marked ready for review");
        Ok(())
    }

    /// Wait until GitHub itself says the pull request can merge at `sha`: 10 minutes at most.
    fn wait_mergeable(&self, n: u64, sha: &str) -> std::result::Result<(), Stop> {
        let mut last = String::new();
        for _ in 0..=30 {
            match self.hub.view(n) {
                Ok(v) => match mergeable(&v.merge_state, v.head == sha) {
                    Mergeable::Yes => return Ok(()),
                    Mergeable::Conflict => {
                        return Err(Stop {
                            state: CONFLICT,
                            detail: format!("GitHub says it conflicts with {}", self.trunk),
                            acting: false,
                        });
                    }
                    Mergeable::NotYet(why) => last = why,
                },
                Err(e) => last = format!("it could not be read ({e:#})"),
            }
            self.sleeper.sleep(20);
        }
        Err(stopped(format!(
            "{last} after 10 minutes. It is not merged; the signed commit stays on its branch"
        )))
    }

    /// Step 7: one squash merge of exactly `sha`, then wait until GitHub says it is merged.
    fn merge(&self, n: u64, sha: &str) -> std::result::Result<(), Stop> {
        let (st, v) = self.hub.send(
            "PUT",
            format!("/repos/{}/pulls/{n}/merge", self.hub.repo),
            merge_body(sha),
        )?;
        if st >= 300 {
            return Err(stopped(format!(
                "GitHub refused to merge it at {} (HTTP {st}: {}). Nothing else was tried",
                short(sha),
                said(&v)
            )));
        }
        for i in 0..=30 {
            if i > 0 {
                self.sleeper.sleep(10);
            }
            if self.hub.merged(n).unwrap_or(false) {
                return Ok(());
            }
        }
        Err(stopped(
            "GitHub took the merge but does not say it is merged after 5 minutes",
        ))
    }

    /// The first pass, over the whole queue in order, on a simulated trunk: each pull request's
    /// change is put on the trunk as the ones before it would leave it. A dry run is this pass
    /// alone. With `apply` and `ahead`, a pull request that can be signed today and will still
    /// merge after the ones before it is signed and pushed here, so the key is asked for at the
    /// start, back to back, and not once per wait.
    fn survey(&mut self, queue: &Queue, apply: bool, ahead: bool) -> Result<Survey> {
        let today = self.git.fetch_trunk(&self.trunk)?;
        let mut sim = today.clone();
        let mut pretend: Vec<u64> = vec![];
        let mut s = Survey {
            outcomes: vec![],
            prepared: BTreeMap::new(),
            acting_stop: false,
        };
        let mut halted = false;
        for e in &queue.prs {
            let mut o = Outcome::new(e);
            if halted {
                o.state = NOT_REACHED.to_string();
            } else if let Err(stop) = self.survey_one(
                &mut o,
                &today,
                &mut sim,
                &mut pretend,
                apply,
                ahead,
                &mut s.prepared,
            ) {
                o.state = stop.state.to_string();
                o.detail = stop.detail;
                s.acting_stop = stop.acting;
                halted = true;
            }
            s.outcomes.push(o);
        }
        Ok(s)
    }

    #[allow(clippy::too_many_arguments)]
    fn survey_one(
        &mut self,
        o: &mut Outcome,
        today: &str,
        sim: &mut String,
        pretend: &mut Vec<u64>,
        apply: bool,
        ahead: bool,
        prepared: &mut BTreeMap<u64, String>,
    ) -> std::result::Result<(), Stop> {
        let n = o.number;
        let view = self.hub.view(n)?;
        o.fill(&view);
        if view.merged {
            o.state = ALREADY_LANDED.to_string();
            return Ok(());
        }
        self.landable(&view)?;
        self.git.fetch_commit(&view.head)?;
        // step 3, on the simulated trunk
        let stood = self.stood(n, &view.head, sim)?;
        match stood.standing {
            Standing::Current => {
                let tree = stood.tree.unwrap_or_default();
                o.detail = stat_words(&self.git.ok(&["diff", "--shortstat", sim.as_str(), &tree])?);
                o.state = if apply { SIGNED_WAITING } else { WOULD_LAND }.to_string();
                o.signed_head = Some(view.head.clone());
                *sim = self.git.pretend(&tree, sim)?;
                pretend.push(n);
                return Ok(());
            }
            Standing::Unverified => return Err(unverified(&view.head, &stood.reason)),
            Standing::NotCurrent => {}
        }
        // step 4, on the simulated trunk: what the commit will be when the loop reaches it
        let built = self.build(n, &view.head, sim, &|m: u64| -> Result<bool> {
            Ok(pretend.contains(&m) || self.hub.merged(m)?)
        })?;
        o.stacked_on = built.stacked_on;
        let mut parent_waits = None;
        if let Some(m) = built.stacked_on
            && !self.hub.merged(m)?
        {
            parent_waits = Some(m);
        }
        // Can it be signed ahead? Only when the commit signed on today's trunk still merges
        // after the ones before it have landed.
        let mut next_tree = built.tree.clone();
        let mut signed: Option<String> = None;
        let later: Option<String> = if !ahead {
            Some("--one-at-a-time".to_string())
        } else if self.strict {
            Some(format!(
                "the rules of {} ask for a branch that is up to date",
                self.trunk
            ))
        } else if let Some(m) = parent_waits {
            Some(format!("it stands on {m}, which lands first"))
        } else {
            let on_today = if sim.as_str() == today {
                Ok(built.clone())
            } else {
                self.build(n, &view.head, today, &|m: u64| -> Result<bool> {
                    self.hub.merged(m)
                })
            };
            match on_today {
                Err(_) => Some(format!(
                    "it does not go onto today's {} on its own",
                    self.trunk
                )),
                Ok(alone) => {
                    let lone = self.git.pretend(&alone.tree, today)?;
                    match self.git.merge_tree(today, sim, &lone)? {
                        Merged::Conflict(files) => Some(format!(
                            "it touches what an earlier one changes: {}",
                            files.join(", ")
                        )),
                        Merged::Clean(t) => {
                            if apply {
                                let s = self.sign_and_push(n, &view, &view.head, today, &alone)?;
                                o.signed_head = Some(s.clone());
                                self.repoint(n, &view)?;
                                signed = Some(s);
                            }
                            next_tree = t;
                            None
                        }
                    }
                }
            }
        };
        o.detail = match &later {
            None => format!("{}; signed at the start", built.stat),
            Some(why) => format!("{}; signed when reached: {why}", built.stat),
        };
        o.state = if signed.is_some() {
            SIGNED_WAITING
        } else {
            WOULD_SIGN
        }
        .to_string();
        if let Some(s) = signed {
            prepared.insert(n, s);
        }
        *sim = self.git.pretend(&next_tree, sim)?;
        pretend.push(n);
        self.note(n, &view.head);
        Ok(())
    }

    /// Steps 1 to 7 for one pull request, when the loop reaches it. `prepared`: the commit this
    /// run signed and pushed for it ahead of time.
    fn land_one(
        &mut self,
        o: &mut Outcome,
        prepared: Option<&str>,
    ) -> std::result::Result<(), Stop> {
        let n = o.number;
        if matches!(o.state.as_str(), STOPPED | CONFLICT | NOT_REACHED) {
            o.detail.clear();
        }
        let view = self.hub.view(n)?;
        if o.head.is_empty() {
            o.fill(&view);
        }
        if view.merged {
            o.state = ALREADY_LANDED.to_string();
            return Ok(());
        }
        self.landable(&view)?;
        let tip = self.git.fetch_trunk(&self.trunk)?;
        // what this run pushed is the head, whatever GitHub's pull request shows a moment later
        let candidate = match prepared {
            Some(s) => s.to_string(),
            None => view.head.clone(),
        };
        self.git.fetch_commit(&candidate)?;
        let stood = self.stood(n, &candidate, &tip)?;
        let new = match stood.standing {
            Standing::Current => {
                eprintln!(
                    "{n}: its head {} is already one signed commit on {}; not signing again",
                    short(&candidate),
                    self.trunk
                );
                candidate.clone()
            }
            Standing::Unverified => return Err(unverified(&candidate, &stood.reason)),
            Standing::NotCurrent => {
                let built = self.build(n, &candidate, &tip, &|m: u64| -> Result<bool> {
                    self.hub.merged(m)
                })?;
                o.stacked_on = built.stacked_on;
                o.detail = built.stat.clone();
                let s = self.sign_and_push(n, &view, &candidate, &tip, &built)?;
                o.signed_head = Some(s.clone());
                let (verified, reason) = self.verified(&s);
                if !verified {
                    return Err(unverified(&s, &reason));
                }
                s
            }
        };
        o.signed_head = Some(new.clone());
        self.repoint(n, &view)?;
        self.wait_for_checks(n, &new)?;
        let again = self.hub.view(n)?;
        if again.draft {
            self.mark_ready(n, &again)?;
            self.sleeper.sleep(15);
            self.wait_for_checks(n, &new)?;
        }
        self.wait_mergeable(n, &new)?;
        // one more reading, for a check that started while GitHub was deciding
        self.wait_for_checks(n, &new)?;
        self.merge(n, &new)?;
        o.state = LANDED.to_string();
        self.audit_after(n, "merged", &o.head, &new, "");
        eprintln!("{n}: landed on {}", self.trunk);
        Ok(())
    }

    /// The whole run. A dry run is the survey alone; `--apply` signs ahead in the survey (unless
    /// `one_at_a_time`), then lands one pull request at a time and stops at the first that fails.
    fn go(&mut self, queue: &Queue, apply: bool, one_at_a_time: bool) -> Result<Vec<Outcome>> {
        let survey = self.survey(queue, apply, !one_at_a_time)?;
        let mut outs = survey.outcomes;
        if !apply {
            return Ok(outs);
        }
        let mut halted = survey.acting_stop;
        for o in outs.iter_mut() {
            let ahead = survey.prepared.get(&o.number);
            if halted {
                // not reached: what landed or is signed stays so, and so does the stop of a
                // signature or a send that ended the first pass
                let keep = match o.state.as_str() {
                    ALREADY_LANDED | SIGNED_WAITING => true,
                    STOPPED | CONFLICT => survey.acting_stop,
                    _ => false,
                };
                if !keep {
                    o.state = NOT_REACHED.to_string();
                    o.detail.clear();
                }
                continue;
            }
            if o.state == ALREADY_LANDED {
                continue;
            }
            if let Err(stop) = self.land_one(o, ahead.map(String::as_str)) {
                o.state = stop.state.to_string();
                o.detail = stop.detail;
                halted = true;
            }
        }
        for o in &outs {
            if matches!(o.state.as_str(), STOPPED | CONFLICT) {
                self.audit_after(
                    o.number,
                    "stopped",
                    &o.head,
                    o.signed_head.as_deref().unwrap_or(""),
                    &o.detail,
                );
            }
        }
        Ok(outs)
    }
}

/// `cake land --queue` / `--prs`. Prints the lines (or `--json`'s one object); `Ok(false)` when a
/// pull request stopped, conflicts or was not reached.
pub fn run(args: &[String]) -> Result<bool> {
    let has = |f: &str| args.iter().any(|a| a == f);
    for f in ["--queue", "--prs", "--github-repo", "--github", "--state"] {
        crate::valued(args, f)?;
    }
    // the flags of the slice landing mean nothing here, and must not be read as agreed to
    for f in [
        "--plan",
        "--pins",
        "--accept-failed",
        "--approval",
        "--signatures-ruling",
        "--sign",
        "--sign-wait",
        "--landed",
    ] {
        if has(f) {
            bail!(
                "cake land --queue / --prs lands ordinary pull requests, with the user's own git signature; {f} belongs to the landing of a plan's slices; nothing was done"
            );
        }
    }
    let queue = match (has("--queue"), has("--prs")) {
        (true, true) => bail!("give --queue or --prs, not both; nothing was done"),
        (true, false) => {
            let file = crate::arg(args, "--queue", "");
            let text = std::fs::read_to_string(&file).with_context(|| format!("read {file}"))?;
            let q = parse_queue(&text).with_context(|| file.clone())?;
            if has("--github-repo") {
                let named = cake_sign::repo_name(&crate::arg(args, "--github-repo", ""))?;
                if named != q.repo {
                    bail!(
                        "--github-repo {named} is not the queue's repo {}; nothing was done",
                        q.repo
                    );
                }
            }
            q
        }
        (false, true) => {
            if !has("--github-repo") {
                bail!("{USAGE}");
            }
            parse_prs(
                &crate::arg(args, "--github-repo", ""),
                &crate::arg(args, "--prs", ""),
            )?
        }
        (false, false) => bail!("{USAGE}"),
    };
    let apply = has("--apply");
    let github = crate::arg(args, "--github", "gh");
    let state = if has("--state") {
        PathBuf::from(crate::arg(args, "--state", ""))
    } else {
        default_state(&queue.repo)?
    };
    std::fs::create_dir_all(&state).with_context(|| format!("create {}", state.display()))?;
    let hub = Hub {
        base: github.clone(),
        repo: queue.repo.clone(),
    };
    // the trunk is what GitHub says it is, never assumed
    let trunk_name = cake_gh::client::default_branch(&github, &queue.repo)?;
    // CAKE_LAND_REMOTE (tests only): the URL the clone fetches from and pushes to
    let url = std::env::var("CAKE_LAND_REMOTE")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| format!("https://github.com/{}.git", queue.repo));
    let git = Git::open(&state, &url)?;
    let trunks = trunk::trunks(&git.0, "origin", &trunk_name, &trunk_name)?;
    // the checks the trunk's rules require, read from GitHub, never a list kept here
    let rules = Value::Array(cake_gh::read::get_all(
        &mut |p: &str| hub.get(p),
        &format!(
            "/repos/{}/rules/branches/{}",
            queue.repo,
            cake_gh::read::enc(&trunk_name)
        ),
        None,
    )?);
    let required = cake_gh::read::required_checks(&rules);
    if required.is_empty() {
        bail!(
            "the rules of {} {trunk_name} name no required check, so nothing says when a pull request has passed; nothing was done",
            queue.repo
        );
    }
    let strict = cake_gh::flatten(&rules).into_iter().any(|r| {
        r["type"] == "required_status_checks"
            && r["parameters"]["strict_required_status_checks_policy"] == true
    });
    let heads_file = state.join("heads");
    let records = if heads_file.exists() {
        parse_heads(&std::fs::read_to_string(&heads_file)?)
            .with_context(|| heads_file.display().to_string())?
    } else {
        vec![]
    };
    let heads = records.iter().map(|r| (r.pr, r.original.clone())).collect();
    let mut land = Land {
        hub,
        git,
        state,
        trunk: trunk_name.clone(),
        trunks,
        required,
        strict,
        records,
        heads,
        sleeper: Sleeper::from_env(),
    };
    let prs = land.go(&queue, apply, has("--one-at-a-time"))?;
    let report = Report {
        repo: queue.repo.clone(),
        trunk: trunk_name,
        why: queue.why.clone(),
        apply,
        prs,
    };
    if has("--json") {
        crate::out(&format!("{}\n", serde_json::to_value(&report)?));
    } else {
        for o in &report.prs {
            crate::out(&format!("{}\n", o.line()));
        }
        if !apply {
            crate::out("dry run: nothing was signed, pushed or merged; --apply does it\n");
        }
    }
    Ok(report.ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    fn run_of(name: &str, status: &str, conclusion: &str) -> Run {
        Run {
            name: name.to_string(),
            status: status.to_string(),
            conclusion: conclusion.to_string(),
            url: String::new(),
        }
    }

    fn need(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_queue_file_gives_the_repository_the_whys_and_the_landing_order() {
        let q = parse_queue(
            "repo = \"Bdelanghe/cake\"\nwhy = \"what is left\"\n\n[[pr]]\nnumber = 218\nwhy = \"no card\"\n\n[[pr]]\nnumber = 217\n",
        )
        .unwrap();
        assert_eq!(q.repo, "bdelanghe/cake");
        assert_eq!(q.why.as_deref(), Some("what is left"));
        assert_eq!(
            q.prs,
            [
                Entry {
                    number: 218,
                    why: Some("no card".to_string())
                },
                Entry {
                    number: 217,
                    why: None
                }
            ]
        );
        assert_eq!(parse_prs("o/r", "218, 217").unwrap().prs, {
            let mut same = q.prs.clone();
            same[0].why = None;
            same
        });
    }

    #[test]
    fn a_queue_with_an_unknown_key_a_repeated_number_or_no_repository_is_refused() {
        for (text, says) in [
            ("repo = \"o/r\"\nbypass = true\n[[pr]]\nnumber = 1\n", "unknown field"),
            ("repo = \"o/r\"\n[[pr]]\nnumber = 1\nsha = \"x\"\n", "unknown field"),
            ("repo = \"o/r\"\n[[pr]]\nnumber = 1\n[[pr]]\nnumber = 1\n", "in the queue twice"),
            ("repo = \"o/r\"\n", "names no pull request"),
            ("repo = \"just-a-name\"\n[[pr]]\nnumber = 1\n", "owner/name"),
            ("[[pr]]\nnumber = 1\n", "repo"),
            ("repo = \"o/r\"\n[[pr]]\nnumber = 0\n", "not a pull request's number"),
            ("repo = \"o/r\"\n[[pr]]\nnumber = 1\nwhy = \"a\\nb\"\n", "more than one line"),
        ] {
            let e = format!("{:#}", parse_queue(text).unwrap_err());
            assert!(e.contains(says), "{text:?}: {e}");
        }
        for (list, says) in [("1,1", "in the queue twice"), ("1,x", "is not one"), ("", "is not one")] {
            let e = format!("{:#}", parse_prs("o/r", list).unwrap_err());
            assert!(e.contains(says), "{list:?}: {e}");
        }
    }

    #[test]
    fn a_head_is_current_only_when_recorded_single_parented_on_the_trunk_clean_and_verified() {
        let good = Facts {
            recorded: true,
            parents: 1,
            parent_on_trunk: true,
            parent_is_tip: false,
            merges_clean: true,
            verified: true,
        };
        // signed earlier, and another pull request landed since: still current
        assert_eq!(standing(&good, false), Standing::Current);
        // where the rules ask for an up-to-date branch, only a commit on the tip is
        assert_eq!(standing(&good, true), Standing::NotCurrent);
        let on_tip = Facts {
            parent_is_tip: true,
            ..good.clone()
        };
        assert_eq!(standing(&on_tip, true), Standing::Current);
        for not in [
            Facts {
                recorded: false,
                ..good.clone()
            },
            Facts {
                parents: 2,
                ..good.clone()
            },
            Facts {
                parent_on_trunk: false,
                ..good.clone()
            },
            Facts {
                merges_clean: false,
                ..good.clone()
            },
        ] {
            assert_eq!(standing(&not, false), Standing::NotCurrent, "{not:?}");
        }
        // its own commit, in place, that GitHub does not verify: no second signature
        let unverified = Facts {
            verified: false,
            ..good
        };
        assert_eq!(standing(&unverified, false), Standing::Unverified);
    }

    #[test]
    fn a_stacked_head_is_merged_against_the_newest_original_head_it_contains() {
        let heads = vec![(226, A.to_string()), (217, B.to_string()), (232, C.to_string())];
        let count = |h: &str| match h {
            A => 5,
            B => 9,
            _ => 20,
        };
        // 229 contains the heads of 226 and 217: the one with more commits is the base
        let got = stacked_base(&heads, 229, &mut |h| h == A || h == B, &mut |h| count(h));
        assert_eq!(got, Some((217, B.to_string())));
        // nothing it contains: it stands on the trunk
        assert_eq!(stacked_base(&heads, 229, &mut |_| false, &mut |h| count(h)), None);
        // a pull request is never stacked on its own earlier head
        assert_eq!(stacked_base(&heads, 232, &mut |h| h == C, &mut |h| count(h)), None);
    }

    #[test]
    fn checks_pass_only_when_calm_on_two_readings_with_every_required_check_reported() {
        let green = [run_of("test", "completed", "success"), run_of("lint", "completed", "skipped")];
        let mut w = Watch::default();
        assert_eq!(w.read(&green, &need(&["test"])), Reading::Wait);
        assert_eq!(
            w.read(&green, &need(&["test"])),
            Reading::Passed("all 2 checks passed or were skipped (test)".to_string())
        );
        // a required check that has not reported is not calm, however green the rest is
        let mut w = Watch::default();
        for _ in 0..5 {
            assert_eq!(w.read(&green, &need(&["test", "unit"])), Reading::Wait);
        }
        // a check that starts between two readings starts the count again
        let mut w = Watch::default();
        let late = [green[0].clone(), run_of("unit", "in_progress", "")];
        assert_eq!(w.read(&green, &need(&["test"])), Reading::Wait);
        assert_eq!(w.read(&late, &need(&["test"])), Reading::Wait);
        assert_eq!(w.read(&green, &need(&["test"])), Reading::Wait);
        assert!(matches!(w.read(&green, &need(&["test"])), Reading::Passed(_)));
    }

    #[test]
    fn a_failed_check_stops_at_once_and_a_cancelled_one_gets_two_minutes() {
        let mut w = Watch::default();
        let red = [run_of("test", "completed", "success"), run_of("unit", "completed", "failure")];
        assert_eq!(
            w.read(&red, &need(&["test"])),
            Reading::Failed("a check failed: unit=failure".to_string())
        );
        let gone = [run_of("test", "completed", "cancelled")];
        let mut w = Watch::default();
        for _ in 0..CANCELLED_READINGS {
            assert_eq!(w.read(&gone, &need(&["test"])), Reading::Wait);
        }
        assert_eq!(
            w.read(&gone, &need(&["test"])),
            Reading::Failed("a check was cancelled and not run again: test".to_string())
        );
        // replaced in time: the count starts again
        let mut w = Watch::default();
        assert_eq!(w.read(&gone, &need(&["test"])), Reading::Wait);
        let again = [run_of("test", "completed", "success")];
        assert_eq!(w.read(&again, &need(&["test"])), Reading::Wait);
        assert!(matches!(w.read(&again, &need(&["test"])), Reading::Passed(_)));
    }

    #[test]
    fn the_wait_for_checks_sleeps_through_the_injected_sleeper_and_gives_up_after_thirty_minutes() {
        let running = vec![run_of("test", "in_progress", "")];
        let mut slept = vec![];
        let e = wait_checks(&mut || running.clone(), &need(&["test"]), &mut |s| slept.push(s))
            .unwrap_err();
        assert!(e.contains("did not finish in 30 minutes"), "{e}");
        assert!(e.contains("still running: test"), "{e}");
        assert_eq!(slept.len(), CHECK_READINGS as usize);
        assert!(slept.iter().all(|s| *s == 20));
        // green from the start: two readings, one sleep between them
        let green = vec![run_of("test", "completed", "success")];
        let mut slept = vec![];
        wait_checks(&mut || green.clone(), &need(&["test"]), &mut |s| slept.push(s)).unwrap();
        assert_eq!(slept, [20]);
    }

    #[test]
    fn github_says_when_a_pull_request_can_merge() {
        for s in ["clean", "CLEAN", "has_hooks", "unstable"] {
            assert_eq!(mergeable(s, true), Mergeable::Yes, "{s}");
        }
        assert_eq!(mergeable("dirty", true), Mergeable::Conflict);
        for s in ["blocked", "behind", "unknown", "draft", ""] {
            assert!(matches!(mergeable(s, true), Mergeable::NotYet(_)), "{s}");
        }
        // clean, but for another head than the one signed: not yet
        assert!(matches!(mergeable("clean", false), Mergeable::NotYet(_)));
    }

    #[test]
    fn the_merge_is_a_squash_of_exactly_the_signed_head_and_carries_nothing_else() {
        let b = merge_body(A);
        let mut keys: Vec<String> = b.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["merge_method", "sha"]);
        assert_eq!(b["merge_method"], "squash");
        assert_eq!(b["sha"], A);
    }

    #[test]
    fn the_lines_say_the_result_first_and_the_json_has_every_key() {
        let mut o = Outcome::new(&Entry {
            number: 218,
            why: Some("no card tells Bobby to run cake stand".to_string()),
        });
        o.title = "cake shop: a behind wip is fleet work".to_string();
        o.state = WOULD_LAND.to_string();
        o.detail = "2 files, +5 -3".to_string();
        assert_eq!(
            o.line(),
            "would land: 218 no card tells Bobby to run cake stand (2 files, +5 -3)"
        );
        o.why = None;
        o.state = LANDED.to_string();
        o.detail.clear();
        assert_eq!(o.line(), "landed: 218 cake shop: a behind wip is fleet work");
        o.state = STOPPED.to_string();
        o.detail = "a check failed: unit=failure".to_string();
        assert_eq!(o.line(), "stopped: 218 a check failed: unit=failure");
        o.state = NOT_REACHED.to_string();
        o.detail.clear();
        assert_eq!(o.line(), "not reached: 218 cake shop: a behind wip is fleet work");
        let report = Report {
            repo: "o/r".to_string(),
            trunk: "main".to_string(),
            why: None,
            apply: false,
            prs: vec![o],
        };
        assert!(!report.ok());
        let v = serde_json::to_value(&report).unwrap();
        let keys = |x: &Value| {
            let mut k: Vec<String> = x.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(keys(&v), ["apply", "prs", "repo", "trunk", "why"]);
        assert_eq!(
            keys(&v["prs"][0]),
            [
                "branch",
                "detail",
                "head",
                "number",
                "signed_head",
                "stacked_on",
                "state",
                "title",
                "why"
            ]
        );
        assert_eq!(v["prs"][0]["state"], "not-reached");
        assert!(v["prs"][0]["signed_head"].is_null());
    }

    #[test]
    fn a_run_is_well_only_when_every_pull_request_landed_or_would() {
        let with = |apply: bool, states: &[&str]| Report {
            repo: "o/r".to_string(),
            trunk: "main".to_string(),
            why: None,
            apply,
            prs: states
                .iter()
                .map(|s| {
                    let mut o = Outcome::new(&Entry {
                        number: 1,
                        why: None,
                    });
                    o.state = s.to_string();
                    o
                })
                .collect(),
        };
        assert!(with(false, &[ALREADY_LANDED, WOULD_LAND, WOULD_SIGN]).ok());
        assert!(!with(false, &[WOULD_SIGN, CONFLICT, NOT_REACHED]).ok());
        assert!(with(true, &[ALREADY_LANDED, LANDED]).ok());
        assert!(!with(true, &[LANDED, SIGNED_WAITING]).ok());
        assert!(!with(true, &[LANDED, STOPPED, NOT_REACHED]).ok());
    }

    #[test]
    fn small_readings_of_git_and_github() {
        assert_eq!(stat_words(" 2 files changed, 5 insertions(+), 3 deletions(-)"), "2 files, +5 -3");
        assert_eq!(stat_words(" 1 file changed, 1 insertion(+)"), "1 file, +1 -0");
        assert_eq!(stat_words(" 1 file changed, 4 deletions(-)"), "1 file, +0 -4");
        assert_eq!(message("Fix it", 7, "- one\n- two\n"), "Fix it (#7)\n\n- one\n- two\n");
        assert_eq!(message("Fix it", 7, ""), "Fix it (#7)\n");
        assert!(has_signature("tree x\nparent y\ngpgsig -----BEGIN\n more\n\nmessage\n"));
        assert!(!has_signature("tree x\nparent y\n\ngpgsig in the message\n"));
        assert_eq!(merged_of(Some(0), &format!("{A}\n")), Some(Merged::Clean(A.to_string())));
        assert_eq!(
            merged_of(Some(1), &format!("{A}\na.txt\nb.txt\n")),
            Some(Merged::Conflict(vec!["a.txt".to_string(), "b.txt".to_string()]))
        );
        assert_eq!(merged_of(Some(128), ""), None);
        assert_eq!(merged_of(Some(0), "not a tree\n"), None);
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(86400 + 3661), "1970-01-02T01:01:01Z");
        assert_eq!(
            parse_heads(&format!("7 {A} {B}\n\n8 {B} {C}\n")).unwrap(),
            [
                Record {
                    pr: 7,
                    original: A.to_string(),
                    signed: B.to_string()
                },
                Record {
                    pr: 8,
                    original: B.to_string(),
                    signed: C.to_string()
                }
            ]
        );
        assert!(parse_heads(&format!("7 {A}\n")).is_err());
        let pr = json!({
            "state": "open", "merged": false, "title": "Fix it", "draft": true, "node_id": "PR_1",
            "mergeable_state": "blocked",
            "head": { "ref": "fix/it", "sha": A, "repo": { "full_name": "O/R" } },
            "base": { "ref": "main" },
        });
        let v = view_of("o/r", 7, &pr).unwrap();
        assert_eq!((v.branch.as_str(), v.head.as_str(), v.base.as_str()), ("fix/it", A, "main"));
        assert!(v.draft && v.same_repo && !v.merged);
        let mut fork = pr.clone();
        fork["head"]["repo"]["full_name"] = "someone/r".into();
        assert!(!view_of("o/r", 7, &fork).unwrap().same_repo);
        let mut headless = pr.clone();
        headless["head"]["sha"] = "main".into();
        assert!(view_of("o/r", 7, &headless).is_err());
    }
}
