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
//! Whose signature a commit carries is cake's own finding, never GitHub's: a head counts as
//! signed (and is not signed again) only when `cake_core::signed_by` verifies, on the commit
//! object in the clone, that Bobby's key compiled into cake signed it (approvers.rs), and every
//! commit `--signer git` makes must verify the same way before it is pushed. GitHub's
//! `verified` is still read, and can only refuse: its rules require a verified commit to merge.
//!
//! `--signer github` is the one other way: GitHub makes the commit itself (GraphQL
//! `createCommitOnBranch`, on a scratch branch at the trunk's tip) and signs it as the account gh
//! acts as, so no key is used at all. It signs only pull requests that account opened, and never a
//! change under `.github/` or one GitHub cannot make exactly (a new executable, a mode change, a
//! link): those stop, for `--signer git`. The commit's tree and its one parent, read from its own
//! rehashed bytes, must be the ones asked for, or nothing is pushed. Such a commit is never
//! counted as signed by Bobby: it is GitHub's web-flow signature, which `cake_core::signed_by`
//! refuses, so it passes nothing that requires his key (`cake verify-signed`, `cake signed-serve`'s
//! push gate). It stands only where GitHub's own rule is the one signature asked for.
//!
//! The decisions are plain functions over values (the queue, [`standing`], [`stacked_base`],
//! [`Watch`], [`mergeable`], the output lines); the effects (git, GitHub, the state directory)
//! are the methods of `Land`. Every sleep goes through one `Sleeper`.
//!
//! State, in `<state>` (`<home>/.local/state/cake-land/<owner>/<name>`, `<home>` from the
//! password database; `--state` exists in a `test-signers` build only):
//! - `clone`: the bare clone, made once and fetched into after;
//! - `heads`: one line `<owner>/<name> <pr> <original head> <signed head>` per signature,
//!   appended and synced BEFORE the push. It is how a second run knows a head as its own signed
//!   commit, and how a pull request stacked on one that landed is merged against that one's
//!   original head. A line of another repository, or an older line that names none
//!   (`<pr> <original> <signed>`), is not trusted: it is skipped, and said;
//! - `landed`: one line `<owner>/<name> <pr> <signed head> <landing commit>` per pull request
//!   PROVEN landed: the landing commit's one parent is the trunk tip the head was built and
//!   checked on, and its tree is the tree built from the approved head on that tip. Nothing else
//!   (GitHub's `merged`, its timeline, another writer's merge) makes a pull request landed;
//! - `land.jsonl`: one JSON line per event (signed, pushed, merged, merged-differs, stopped);
//! - `message-<pr>.txt`: the message of the last commit signed for that pull request.
//!
//! git and gh run by one exact path each ([`Tools`]), in an environment cleared of the caller's
//! (git with no system or global configuration), so no variable of the caller's redirects them.
//!
//! A run also writes a record, `<runs>/<stamp>-cake-land-<pid>-<unique>.json`, at each step (runs.rs), which
//! `cake runs` lists; and no wait is silent: each retry, failed GitHub call and wait says so on
//! stderr, a wait at least once a minute.
//!
//! - `lock`: locked by the operating system for the run that holds this state directory, and
//!   let go when it ends, however it ends; it holds that run's pid. A second run stops before it
//!   reads anything.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use cake_core::{signed_by, trunk};
use cake_gh::land::Run;

use crate::runs::{self, Recorder};

pub const LANDED: &str = "landed";
pub const ALREADY_LANDED: &str = "already-landed";
pub const WOULD_LAND: &str = "would-land";
pub const WOULD_SIGN: &str = "would-sign";
pub const SIGNED_WAITING: &str = "signed-waiting";
pub const CONFLICT: &str = "conflict";
pub const STOPPED: &str = "stopped";
pub const NOT_REACHED: &str = "not-reached";

const USAGE: &str = "usage: cake land --queue <file.toml> [--apply] [--one-at-a-time] [--json] [--state DIR] [--heads-from FILE]... [--at N@HEAD,...] [--signer git|github] [--github gh]\n       cake land --github-repo owner/name --prs 218,219@<head commit> [--apply] [--one-at-a-time] [--json] [--state DIR] [--heads-from FILE]... [--at N@HEAD,...] [--signer git|github] [--github gh]";

// ---------------------------------------------------------------- who signs

/// Who signs the one commit a landing makes (`--signer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signer {
    /// `git commit-tree -S` under the user's own git configuration (the default)
    Git,
    /// GitHub, as the account gh acts as: GraphQL `createCommitOnBranch`
    GitHub,
}

pub fn signer_of(word: &str) -> Result<Signer> {
    match word {
        "git" => Ok(Signer::Git),
        "github" => Ok(Signer::GitHub),
        _ => bail!("--signer is git or github, not `{word}`; nothing was done"),
    }
}

/// One path of the change GitHub is asked to make: its blob in the built tree, or `None` to delete it.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub path: String,
    pub blob: Option<String>,
}

/// The change from the trunk's tree to the built tree, from `git diff-tree -r -z --no-renames`,
/// as `createCommitOnBranch` can make it, or why it cannot. GitHub keeps a modified file's mode
/// and gives a new file 100644 (measured 2026-12-12 on bdelanghe/cake), and it takes no links
/// and no submodules. A path under `.github/` is refused too: workflows and repository settings
/// keep the user's own key, so a change cannot rewrite the checks that gate it and land itself.
pub fn github_changes(raw: &[u8]) -> std::result::Result<Vec<Change>, String> {
    let text = String::from_utf8_lossy(raw);
    let mut fields = text.split('\0').filter(|f| !f.is_empty());
    let mut out = vec![];
    while let Some(meta) = fields.next() {
        let path = fields
            .next()
            .ok_or_else(|| format!("git diff-tree gave `{meta}` with no path"))?
            .to_string();
        let m: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [from, to, _, blob, status] = m[..] else {
            return Err(format!("git diff-tree gave `{meta}`, not a change"));
        };
        if path == ".github" || path.starts_with(".github/") {
            return Err(format!(
                "it changes {path}, under .github/, which keeps your own key"
            ));
        }
        let regular = |mode: &str| mode == "100644" || mode == "100755";
        match status {
            "A" if to == "100644" => out.push(Change {
                path,
                blob: Some(blob.to_string()),
            }),
            "A" => {
                return Err(format!(
                    "it adds {path} with mode {to}, and GitHub makes a new file 100644"
                ));
            }
            "M" if from == to && regular(to) => out.push(Change {
                path,
                blob: Some(blob.to_string()),
            }),
            "D" if regular(from) => out.push(Change { path, blob: None }),
            _ => {
                return Err(format!(
                    "it changes {path} from mode {from} to {to} ({status}), which GitHub cannot make"
                ));
            }
        }
    }
    Ok(out)
}

/// Standard base64, padded: what GraphQL's `Base64String` takes.
pub fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            s.push(if i <= c.len() {
                A[(n >> shift) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    s
}

/// The request that has GitHub make one commit on `branch`, whose head must be `head`:
/// `message`'s first line is the headline, the rest the body.
pub fn commit_on_branch(
    repo: &str,
    branch: &str,
    head: &str,
    message: &str,
    adds: &[(String, String)],
    dels: &[String],
) -> Value {
    let (headline, body) = message.split_once('\n').unwrap_or((message, ""));
    json!({
        "query": "mutation($repo: String!, $branch: String!, $head: GitObjectID!, $headline: String!, $body: String!, $add: [FileAddition!]!, $del: [FileDeletion!]!) { createCommitOnBranch(input: {branch: {repositoryNameWithOwner: $repo, branchName: $branch}, expectedHeadOid: $head, message: {headline: $headline, body: $body}, fileChanges: {additions: $add, deletions: $del}}) { commit { oid } } }",
        "variables": {
            "repo": repo,
            "branch": branch,
            "head": head,
            "headline": headline.trim(),
            "body": body.trim(),
            "add": adds.iter().map(|(p, c)| json!({ "path": p, "contents": c })).collect::<Vec<_>>(),
            "del": dels.iter().map(|p| json!({ "path": p })).collect::<Vec<_>>(),
        },
    })
}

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
    head: Option<String>,
}

/// One pull request of the queue.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub number: u64,
    pub why: Option<String>,
    /// the head commit the queue was written for: any other head stops this pull request
    /// before a signature
    pub head: Option<String>,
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
        let head = match e.head.map(|h| h.trim().to_ascii_lowercase()) {
            Some(h) if !trunk::is_commit_id(&h) => bail!(
                "pull request {}: its head `{h}` is not a full commit id; nothing was done",
                e.number
            ),
            h => h,
        };
        out.push(Entry {
            number: e.number,
            why,
            head,
        });
    }
    Ok(Queue {
        repo,
        why: one_line("the queue", why)?,
        prs: out,
    })
}

/// The queue a `--queue` file declares: `repo`, an optional `why`, and `[[pr]]` tables of
/// `number`, an optional `why` and an optional `head` (a full commit id), in landing order.
pub fn parse_queue(text: &str) -> Result<Queue> {
    let f: QueueFile = toml::from_str(text)
        .map_err(|e| anyhow::anyhow!("not a landing queue: {e}; nothing was done"))?;
    let prs = f
        .pr
        .into_iter()
        .map(|p| Entry {
            number: p.number,
            why: p.why,
            head: p.head,
        })
        .collect();
    queue_of(&f.repo, f.why, prs)
}

/// The queue `--github-repo o/r --prs 1,2@<head>,3` names: the same thing without the whys.
/// `N@<full commit id>` is the queue file's `head`.
pub fn parse_prs(repo: &str, list: &str) -> Result<Queue> {
    let mut prs = vec![];
    for word in list.split(',') {
        let w = word.trim();
        let (digits, head) = match w.split_once('@') {
            Some((d, h)) => (d, Some(h.to_string())),
            None => (w, None),
        };
        let number: u64 = digits.parse().map_err(|_| {
            anyhow::anyhow!(
                "--prs takes pull request numbers separated by commas (N, or N@<head commit>), and `{w}` is not one; nothing was done"
            )
        })?;
        prs.push(Entry {
            number,
            why: None,
            head,
        });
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
    /// the commit a merged pull request became on its base (`merge_commit_sha`)
    pub merge_commit: String,
    /// who opened it (`user.login`)
    pub author: String,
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
        merge_commit: text(&v["merge_commit_sha"]),
        author: text(&v["user"]["login"]),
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

/// `<owner>/<name>`, as a record's first word: one slash, neither side empty.
fn is_repo_word(w: &str) -> bool {
    w.split_once('/')
        .is_some_and(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/'))
}

/// The lines of `<state>/heads` that are `repo`'s, and how many lines were not trusted: a line
/// of another repository, or an older line that names no repository (`<pr> <original>
/// <signed>`, written before records were keyed by repository) is skipped, never read as this
/// repository's; nothing is migrated. A line of neither shape is an error.
pub fn parse_heads(repo: &str, text: &str) -> Result<(Vec<Record>, usize)> {
    let mut out = vec![];
    let mut skipped = 0;
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.len(), w.get(1).and_then(|n| n.parse::<u64>().ok())) {
            (4, Some(pr))
                if is_repo_word(w[0])
                    && trunk::is_commit_id(w[2])
                    && trunk::is_commit_id(w[3]) =>
            {
                if w[0] != repo {
                    skipped += 1;
                    continue;
                }
                out.push(Record {
                    pr,
                    original: w[2].to_string(),
                    signed: w[3].to_string(),
                })
            }
            (3, _)
                if w[0].parse::<u64>().is_ok()
                    && trunk::is_commit_id(w[1])
                    && trunk::is_commit_id(w[2]) =>
            {
                skipped += 1;
            }
            _ => bail!(
                "line {} of the heads record is not `<owner>/<name> <pr> <original head> <signed head>`; nothing was done",
                i + 1
            ),
        }
    }
    Ok((out, skipped))
}

/// One pull request proven landed: its signed head, and the commit it became on the trunk.
#[derive(Debug, Clone, PartialEq)]
pub struct Landing {
    pub pr: u64,
    pub signed: String,
    pub commit: String,
}

/// The lines of `<state>/landed` that are `repo`'s (`<owner>/<name> <pr> <signed head> <landing
/// commit>`); another repository's are not read. A line of another shape is an error.
pub fn parse_landed(repo: &str, text: &str) -> Result<Vec<Landing>> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.len(), w.get(1).and_then(|n| n.parse::<u64>().ok())) {
            (4, Some(pr))
                if is_repo_word(w[0])
                    && trunk::is_commit_id(w[2])
                    && trunk::is_commit_id(w[3]) =>
            {
                if w[0] == repo {
                    out.push(Landing {
                        pr,
                        signed: w[2].to_string(),
                        commit: w[3].to_string(),
                    });
                }
            }
            _ => bail!(
                "line {} of the landing record is not `<owner>/<name> <pr> <signed head> <landing commit>`; nothing was done",
                i + 1
            ),
        }
    }
    Ok(out)
}

/// The lines of a `--heads-from` file, the landing script's own record, that are `repo`'s:
/// `<owner>/<name> <pr> <original head>` (a fourth word is allowed and ignored); another
/// repository's lines are not read, and a line that names no repository is refused. They say
/// only what a later pull request may stand on: no commit in such a file counts as signed by
/// this state directory, and none as landed (a pull request stacked on one is landed only once
/// that one has a landing record here).
pub fn parse_script_heads(repo: &str, text: &str) -> Result<Vec<(u64, String)>> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.len(), w.get(1).and_then(|n| n.parse::<u64>().ok())) {
            (3 | 4, Some(pr)) if is_repo_word(w[0]) && trunk::is_commit_id(w[2]) => {
                if w[0] == repo {
                    out.push((pr, w[2].to_string()));
                }
            }
            _ => bail!(
                "line {} is not `<owner>/<name> <pr> <original head>`; nothing was done",
                i + 1
            ),
        }
    }
    Ok(out)
}

/// Is `head` the head the queue names for this pull request, or a commit this state directory
/// signed in its place (at once, or after signing again)?
pub fn is_queued_head(records: &[Record], pr: u64, head: &str, queued: &str) -> bool {
    let mut at = head;
    for _ in 0..=records.len() {
        if at == queued {
            return true;
        }
        match records.iter().find(|r| r.pr == pr && r.signed == at) {
            Some(r) => at = r.original.as_str(),
            None => return false,
        }
    }
    false
}

/// The newest run of each check name in a check-runs list (`{check_runs: [...]}`; run ids grow,
/// so the highest id per name is the newest). Read without the generated types, so a conclusion
/// they do not know (`stale`) is a conclusion to judge, not a list that cannot be read. A run with
/// a conclusion is finished whatever its `status` reads: GitHub left cake#372's nix run reading
/// `in_progress` with conclusion `success` (2026-12-15), and a wait on it ran to its stop. A
/// `completed_at` alone is not enough: a re-run can carry the old one while it goes again.
pub fn newest_runs(v: &Value) -> Result<Vec<Run>> {
    let list = v["check_runs"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("not a check-runs list"))?;
    let mut by: BTreeMap<String, (i64, Run)> = BTreeMap::new();
    for r in list {
        let (Some(id), Some(name), Some(status)) =
            (r["id"].as_i64(), r["name"].as_str(), r["status"].as_str())
        else {
            bail!("a check run without an id, a name or a status");
        };
        if by.get(name).is_none_or(|x| x.0 < id) {
            let conclusion = r["conclusion"].as_str().unwrap_or("");
            let done = !conclusion.is_empty();
            let run = Run {
                name: name.to_string(),
                status: if done { "completed" } else { status }.to_string(),
                conclusion: conclusion.to_string(),
                url: r["html_url"].as_str().unwrap_or("").to_string(),
            };
            by.insert(name.to_string(), (id, run));
        }
    }
    Ok(by.into_values().map(|x| x.1).collect())
}

/// The names in `squash` (one per line, as `git diff --name-only` prints them) that are not in
/// `own`, in order: what a squash would change beyond the pull request's own change.
pub fn files_outside(squash: &str, own: &str) -> Vec<String> {
    let own: BTreeSet<&str> = own.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    squash
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !own.contains(l))
        .map(String::from)
        .collect()
}

/// The host `GH_HOST` would send gh to, when it is not github.com: the signed commit is pushed
/// to github.com, so the pull requests, the rules and the merge must be read and sent there too.
pub fn other_host(github: &str, gh_host: Option<&str>) -> Option<String> {
    let h = gh_host?.trim();
    (github == "gh" && !h.is_empty() && !h.eq_ignore_ascii_case("github.com"))
        .then(|| h.to_string())
}

/// `--at 218@<head>,219@<head>`: the head each named pull request must still have, as a queue
/// file's `head` would say. Every number must be in the queue, and a head the queue already names
/// must be the same one.
pub fn pin_heads(queue: &mut Queue, list: &str) -> Result<()> {
    for word in list.split(',').map(str::trim).filter(|w| !w.is_empty()) {
        let Some((digits, head)) = word.split_once('@') else {
            bail!("--at takes N@<head commit> separated by commas, and `{word}` is not one; nothing was done");
        };
        let number: u64 = digits.parse().map_err(|_| {
            anyhow::anyhow!("--at: `{digits}` is not a pull request's number; nothing was done")
        })?;
        let head = head.trim().to_ascii_lowercase();
        if !trunk::is_commit_id(&head) {
            bail!("--at: pull request {number}'s head `{head}` is not a full commit id; nothing was done");
        }
        let Some(e) = queue.prs.iter_mut().find(|e| e.number == number) else {
            bail!("--at names pull request {number}, which is not in the queue; nothing was done");
        };
        match &e.head {
            Some(h) if *h != head => bail!(
                "pull request {number}: --at says {head} and the queue says {h}; nothing was done"
            ),
            _ => e.head = Some(head),
        }
    }
    Ok(())
}

/// The command that does what a dry run showed: the same words, an `--at` naming the head the
/// dry run read for each pull request still to land (so the run that acts signs only what was
/// shown), then `--apply`. A word with anything but plain characters in it is quoted for a shell.
pub fn apply_command(args: &[String], read: &[(u64, String)]) -> String {
    let mut words = vec!["cake".to_string()];
    let mut skip = false;
    for a in args {
        if std::mem::take(&mut skip) {
            continue;
        }
        if a == "--at" {
            skip = true;
            continue;
        }
        let plain = !a.is_empty()
            && a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./,:@=+".contains(c));
        words.push(if plain {
            a.clone()
        } else {
            format!("'{}'", a.replace('\'', "'\\''"))
        });
    }
    let at: Vec<String> = read
        .iter()
        .filter(|(_, h)| trunk::is_commit_id(h))
        .map(|(n, h)| format!("{n}@{h}"))
        .collect();
    if !at.is_empty() {
        words.push("--at".to_string());
        words.push(at.join(","));
    }
    words.push("--apply".to_string());
    words.join(" ")
}

/// The lock on a state directory: an exclusive lock the operating system holds on `<state>/lock`
/// for as long as this run's file is open. It is let go when the run ends, however it ends (a
/// killed run included), so there is no holder to check and nothing to take over. The file
/// stays; it holds the last holder's pid, for the message only.
struct Lock(#[allow(dead_code)] std::fs::File);

impl Lock {
    fn take(state: &Path) -> Result<Lock> {
        use std::io::{Read, Seek, Write};
        let path = state.join("lock");
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open the lock {}", path.display()))?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                let mut pid = String::new();
                let _ = f.read_to_string(&mut pid);
                let pid = pid.trim();
                let who = if pid.is_empty() {
                    String::new()
                } else {
                    format!("pid {pid}, ")
                };
                bail!(
                    "another cake land is running here ({who}lock {}); nothing was done",
                    path.display()
                );
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("lock {}", path.display()));
            }
        }
        f.set_len(0)?;
        f.rewind()?;
        writeln!(f, "{}", std::process::id())?;
        Ok(Lock(f))
    }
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
    /// the commit is this landing's own, by cake's own finding on its rehashed bytes: Bobby's
    /// pinned key signed it (`--signer git`), or (`--signer github`) this very run asked GitHub
    /// for it and its tree and parent are the ones asked for. The second is NOT a signature:
    /// a commit GitHub made is never counted as signed by Bobby, only as made by this run.
    /// Nothing GitHub says sets it.
    pub own_commit: bool,
    /// GitHub says the commit is verified: it can only refuse, never stand in for `own_commit`
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Standing {
    /// signed and current: no new signature
    Current,
    /// it is this landing's own signed commit, cake verified its signature, and it still fits,
    /// but GitHub does not show it as verified: a new signature by the same key would fare no
    /// better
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
        || !f.own_commit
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

/// The wait for the checks of one commit, judged on the seconds waited so far (`elapsed`, set by
/// the wait before each reading): readings come on an event (the CI doorbell) or 20 seconds apart.
#[derive(Debug, Default)]
pub struct Watch {
    pub elapsed: u64,
    cancelled_since: Option<u64>,
    calm: u32,
}

/// Seconds before the wait gives up: 30 minutes.
const CHECK_SECS: u64 = 1800;
/// Seconds a cancelled run has to be replaced in: 2 minutes.
const CANCELLED_SECS: u64 = 120;
/// Seconds between two readings without a doorbell, and before the reading that confirms a calm one.
const SETTLE_SECS: u64 = 20;
/// A run cancelled by its job's `timeout-minutes` (cake's own word, from the run's annotation, never
/// GitHub's): not final. It waits, as a running check does, until a re-run of it concludes, or the
/// wait gives up; a timeout while waiting for a runner says nothing about the change.
pub const TIMEOUT_CANCELLED: &str = "cancelled-by-job-timeout";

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
            .filter(|r| r.status != "completed" || r.conclusion == TIMEOUT_CANCELLED)
            .map(|r| r.name.as_str())
            .collect();
        let bad: Vec<String> = runs
            .iter()
            .filter(|r| {
                r.status == "completed"
                    && !matches!(
                        r.conclusion.as_str(),
                        "success" | "skipped" | "neutral" | "cancelled" | TIMEOUT_CANCELLED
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
            self.cancelled_since = None;
        } else {
            let since = *self.cancelled_since.get_or_insert(self.elapsed);
            if self.elapsed - since > CANCELLED_SECS {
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
        if self.elapsed >= CHECK_SECS {
            let timed: Vec<&str> = runs
                .iter()
                .filter(|r| r.conclusion == TIMEOUT_CANCELLED)
                .map(|r| r.name.as_str())
                .collect();
            return Reading::Failed(format!(
                "its checks did not finish in 30 minutes (not reported: {}; still running: {}; cancelled by their job timeout and not re-run: {})",
                or_none(&missing),
                or_none(&pending),
                or_none(&timed)
            ));
        }
        Reading::Wait
    }

    /// How long the next wait may be, at most: a calm reading is confirmed after
    /// [`SETTLE_SECS`], a cancelled run is read again when its two minutes end, and otherwise only
    /// the deadline bounds it (an event ends any wait early).
    pub fn next_wait(&self) -> u64 {
        let mut w = CHECK_SECS.saturating_sub(self.elapsed).max(1);
        if self.calm > 0 {
            w = w.min(SETTLE_SECS);
        }
        if let Some(since) = self.cancelled_since {
            w = w.min((since + CANCELLED_SECS + 1).saturating_sub(self.elapsed).max(1));
        }
        w
    }
}

/// Wait until every check of one commit has passed: `read` gives the newest run of each name,
/// `sleep` waits at most that many seconds (less when a CI event comes) and gives the seconds it
/// waited. `Ok` with a summary, or `Err` with why the landing stops.
pub fn wait_checks(
    read: &mut dyn FnMut() -> std::result::Result<Vec<Run>, String>,
    required: &[String],
    sleep: &mut dyn FnMut(u64) -> u64,
) -> std::result::Result<String, String> {
    wait_checks_noting(read, required, sleep, &mut |_| {})
}

/// [`wait_checks`] that says what it is doing: `note` gets a line for every failed read (with what
/// GitHub answered), and one line a minute of waiting, naming the minutes elapsed and the checks
/// still pending or not yet reported.
pub fn wait_checks_noting(
    read: &mut dyn FnMut() -> std::result::Result<Vec<Run>, String>,
    required: &[String],
    sleep: &mut dyn FnMut(u64) -> u64,
    note: &mut dyn FnMut(String),
) -> std::result::Result<String, String> {
    let mut watch = Watch::default();
    // a read that fails is not "nothing has reported": after three in a row the wait stops
    // with what the read said (a rate limit, a token that expired)
    let mut unread = 0;
    // seconds slept so far, and the whole minutes already said
    let mut waited = 0u64;
    let mut said = 0u64;
    loop {
        match read() {
            Err(e) => {
                unread += 1;
                note(format!(
                    "the checks could not be read ({e}); read {unread} of 3 in a row"
                ));
                if unread >= 3 {
                    return Err(format!(
                        "its checks could not be read, three times in a row ({e})"
                    ));
                }
                waited += sleep(SETTLE_SECS);
            }
            Ok(runs) => {
                unread = 0;
                watch.elapsed = waited;
                match watch.read(&runs, required) {
                    Reading::Passed(s) => return Ok(s),
                    Reading::Failed(s) => return Err(s),
                    Reading::Wait => {
                        waited += sleep(watch.next_wait());
                        if waited / 60 > said {
                            said = waited / 60;
                            let pending: Vec<&str> = runs
                                .iter()
                                .filter(|r| r.status != "completed")
                                .map(|r| r.name.as_str())
                                .collect();
                            let missing: Vec<&str> = required
                                .iter()
                                .filter(|r| !runs.iter().any(|x| x.name == **r))
                                .map(String::as_str)
                                .collect();
                            note(format!(
                                "still waiting for the checks, {said} min elapsed (pending: {}; not reported: {})",
                                or_none(&pending),
                                or_none(&missing)
                            ));
                        }
                    }
                }
            }
        }
    }
}

/// The newest run of each check name that was cancelled and has annotations: `(id, name)`. Only
/// these are asked why (one GET each, once).
pub fn cancelled_with_annotations(v: &Value) -> Vec<(i64, String)> {
    let mut by: BTreeMap<String, &Value> = BTreeMap::new();
    for r in v["check_runs"].as_array().into_iter().flatten() {
        let (Some(id), Some(name)) = (r["id"].as_i64(), r["name"].as_str()) else { continue };
        if by.get(name).is_none_or(|x| x["id"].as_i64().unwrap_or(0) < id) {
            by.insert(name.to_string(), r);
        }
    }
    by.into_iter()
        .filter(|(_, r)| {
            r["conclusion"] == "cancelled" && r["output"]["annotations_count"].as_u64().unwrap_or(0) > 0
        })
        .filter_map(|(n, r)| Some((r["id"].as_i64()?, n)))
        .collect()
}

/// A check run's annotations say its job ran out of `timeout-minutes` (GitHub's text: "The job
/// running on runner … has exceeded the maximum execution time of 2 minutes.").
pub fn is_job_timeout(annotations: &Value) -> bool {
    annotations.as_array().into_iter().flatten().any(|a| {
        a["message"].as_str().is_some_and(|m| m.contains("exceeded the maximum execution time"))
    })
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

/// The signed commit's message: the pull request's title, a blank line, then the bullets. The
/// title carries no `(#<n>)`: GitHub's squash of a one-commit pull request takes this subject and
/// adds the number itself, and a subject that already had it landed as `… (#218) (#218)`.
pub fn message(title: &str, bullets: &str) -> String {
    let mut m = format!("{}\n", title.trim());
    let b = bullets.trim();
    if !b.is_empty() {
        m.push('\n');
        m.push_str(b);
        m.push('\n');
    }
    m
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
    /// the head the queue names for it (`head = "…"`, `--prs N@…`), when it names one
    pub queued_head: Option<String>,
}

impl Outcome {
    fn new(e: &Entry) -> Outcome {
        Outcome {
            number: e.number,
            why: e.why.clone(),
            queued_head: e.head.clone(),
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
        self.first_not_ok().is_none()
    }

    /// The first pull request that did not do what was asked.
    pub fn first_not_ok(&self) -> Option<&Outcome> {
        self.prs.iter().find(|o| {
            !if self.apply {
                matches!(o.state.as_str(), LANDED | ALREADY_LANDED)
            } else {
                matches!(o.state.as_str(), WOULD_LAND | WOULD_SIGN | ALREADY_LANDED)
            }
        })
    }
}

// ---------------------------------------------------------------- effects: time, files

/// Every sleep of a landing. `CAKE_LAND_POLL_MS` (read by a `test-signers` build only) replaces
/// each sleep's length with that many milliseconds, so a test does not wait 20 seconds between
/// two readings.
struct Sleeper(Option<u64>);

impl Sleeper {
    fn from_env() -> Sleeper {
        Sleeper(
            crate::test_env("CAKE_LAND_POLL_MS")
                .and_then(|v| v.to_str().and_then(|v| v.parse().ok())),
        )
    }

    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_millis(
            self.0.unwrap_or(secs * 1000),
        ));
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` of unix seconds.
pub(crate) fn utc(unix: u64) -> String {
    let s = unix % 86400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        cake_gh::shop::iso_day(unix),
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

pub(crate) fn now() -> u64 {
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

/// The state directory: `<home>/.local/state/cake-land/<owner>/<name>`, `<home>` the account's
/// from the password database. No variable of the caller's (`XDG_STATE_HOME`, `HOME`) moves it,
/// and owner and name are two directories, so `a-b/c` and `a/b-c` never share one.
fn default_state(home: &Path, repo: &str) -> Result<PathBuf> {
    let Some((owner, name)) = repo.split_once('/').filter(|_| is_repo_word(repo)) else {
        bail!("`{repo}` is not owner/name; nothing was done");
    };
    Ok(home.join(".local/state/cake-land").join(owner).join(name))
}

// ---------------------------------------------------------------- the programs a landing runs

/// The programs a landing runs and the home they run under, each by one exact path (main.rs's
/// `land_tools`: the store paths the nix build compiled in, `cake_core::pinned_tools`; `<home>`
/// from the password database). Every git and gh child gets [`Tools::git_env`] or [`Tools::gh_env`] and nothing of
/// the caller's environment.
#[derive(Debug, Clone)]
pub struct Tools {
    pub home: PathBuf,
    pub git: PathBuf,
    pub gh: PathBuf,
}

impl Tools {
    /// What every child starts from: `HOME` (the account's), a `PATH` of the system's own
    /// directories only (no profile under any home: git and gh are run by their pinned paths and
    /// look nothing up), and the C locale. The caller's environment is
    /// cleared first, so none of its variables (`GIT_*`, `GH_*`, `GITHUB_TOKEN`, `XDG_*`,
    /// `BASH_ENV`, `ENV`, `LD_PRELOAD`, `DYLD_*`, its `PATH`, its `HOME`) reaches one.
    pub fn base_env(&self) -> Vec<(String, OsString)> {
        vec![
            ("HOME".to_string(), self.home.clone().into_os_string()),
            ("PATH".to_string(), OsString::from("/usr/bin:/bin")),
            ("LANG".to_string(), OsString::from("C")),
            ("LC_ALL".to_string(), OsString::from("C")),
        ]
    }

    /// git's: no system and no global configuration (the clone's own is the only one read), no
    /// prompt, no replacement objects.
    pub fn git_env(&self) -> Vec<(String, OsString)> {
        let mut e = self.base_env();
        for (k, v) in [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ] {
            e.push((k.to_string(), OsString::from(v)));
        }
        e
    }

    /// gh's: github.com, no prompt, no update check. gh finds its own credential under `HOME`
    /// (its configuration and the system keychain); no `GH_TOKEN`, `GITHUB_TOKEN` or
    /// `GH_CONFIG_DIR` is passed.
    pub fn gh_env(&self) -> Vec<(String, OsString)> {
        let mut e = self.base_env();
        for (k, v) in [
            ("GH_HOST", "github.com"),
            ("GH_PROMPT_DISABLED", "1"),
            ("GH_NO_UPDATE_NOTIFIER", "1"),
        ] {
            e.push((k.to_string(), OsString::from(v)));
        }
        e
    }

    /// The one credential helper git is given for github.com (the global configuration is not
    /// read, so the user's is not there): this gh, by its exact path.
    fn credential_helper(&self) -> Result<String> {
        let gh = self.gh.to_string_lossy();
        if gh.contains('\'') {
            bail!("{gh}: a path with a quote in it is not used as git's credential helper; nothing was done");
        }
        Ok(format!(
            "credential.https://github.com.helper=!'{gh}' auth git-credential"
        ))
    }
}

// ---------------------------------------------------------------- effects: git, in the landing's own clone

/// Where the trunk's tip is kept in the clone.
const TRUNK_REF: &str = "refs/cake-land/trunk";

/// The landing's own bare clone, and the git that runs in it.
struct Git(PathBuf, Tools);

impl Git {
    /// Is the branch on the remote anywhere but `head` (or gone)? Read with git itself
    /// (`ls-remote`), through the same sealed git; a read that fails says no.
    fn branch_moved(&self, branch: &str, head: &str) -> bool {
        self.ok(&["ls-remote", "origin", &format!("refs/heads/{branch}")])
            .is_ok_and(|out| out.split_whitespace().next() != Some(head))
    }

    /// `<state>/clone`: made once (`git init --bare`, one remote), reused after. Only what a
    /// landing needs is ever fetched into it.
    fn open(state: &Path, url: &str, tools: &Tools) -> Result<Git> {
        let dir = state.join("clone");
        let g = Git(dir.clone(), tools.clone());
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

    /// git in the clone, and nowhere else: the one git ([`Tools`]), in [`Tools::git_env`] and
    /// nothing of the caller's (a `GIT_DIR`, `GIT_CONFIG_*`, `GIT_EXEC_PATH`, `GIT_SSH_COMMAND`,
    /// `GIT_ASKPASS` or `PATH` of the caller's would send it elsewhere or run another program).
    /// Its one credential helper for github.com is the one gh.
    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.1.git);
        c.env_clear()
            .envs(self.1.git_env())
            .arg("-C")
            .arg(&self.0)
            .args(["-c", "credential.helper="]);
        if let Ok(helper) = self.1.credential_helper() {
            c.args(["-c", &helper]);
        }
        c
    }

    fn raw(&self, a: &[&str]) -> Result<std::process::Output> {
        self.cmd()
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
        let o = self.cmd()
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

    /// THE signature: `git commit-tree -S` of `tree` on `parent`, with the user's own signing key
    /// (`user.signingkey`, never passed here) and the touch it asks for. The format and the
    /// program are fixed (`approvers::git_signing_args`: ssh, by `signed_by::SSH_KEYGEN`), never
    /// the ambient `gpg.ssh.program` or `PATH`. git's prompts go to the terminal (stdin and
    /// stderr are the caller's). An error unless the commit git made is exactly what was asked
    /// for, by cake's own reading of its rehashed bytes: Bobby's pinned key signed it, its tree
    /// is `tree` and its one parent is `parent`. Anything else is never recorded or pushed.
    fn sign(
        &self,
        tree: &str,
        parent: &str,
        message_file: &Path,
        check: &signed_by::Verifier,
    ) -> Result<String> {
        // the one step that reads the account's own git configuration (`<home>/.gitconfig`,
        // home from the password database, never the caller's): the key is the user's; the format
        // and the signing program are fixed by `git_signing_args`. Its agent is the caller's
        // `SSH_AUTH_SOCK`, if any. What it signed is held to the pinned key below, so neither can
        // make anything else pass.
        let mut c = self.cmd();
        c.env_remove("GIT_CONFIG_GLOBAL");
        if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK") {
            c.env("SSH_AUTH_SOCK", sock);
        }
        let o = c
            .args(crate::approvers::git_signing_args())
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
        let made = check
            .verify(&self.0, &sha)
            .context("the commit git made is not signed by the pinned key")?;
        let made = signed_by::Parts {
            tree: made.tree,
            parents: made.parents,
        };
        held_to(&made, &sha, tree, parent)?;
        Ok(sha)
    }
}

/// A commit made on request is the one asked for: its tree is `tree` and its one parent is
/// `parent`, as its own rehashed bytes say (`signed_by`), not as git or GitHub reports them.
fn held_to(made: &signed_by::Parts, sha: &str, tree: &str, parent: &str) -> Result<()> {
    if made.tree != tree {
        bail!(
            "the commit made, {}, holds the tree {}, not the tree asked for, {}",
            short(sha),
            short(&made.tree),
            short(tree)
        );
    }
    if made.parents != [parent.to_string()] {
        bail!(
            "the commit made, {}, stands on {}, not on {} alone as asked",
            short(sha),
            if made.parents.is_empty() {
                "no parent".to_string()
            } else {
                made.parents.iter().map(|p| short(p)).collect::<Vec<_>>().join(" and ")
            },
            short(parent)
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- effects: GitHub

/// GitHub, through the one gh ([`Tools`]) in [`Tools::gh_env`] and nothing of the caller's:
/// github.com only (`--hostname github.com`); `CAKE_GH` and `CAKE_GITHUB` are not read.
struct Hub {
    repo: String,
    tools: Tools,
}

impl Hub {
    fn send(&self, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
        cake_gh::client::send_gh_sealed(
            &self.tools.gh,
            &self.tools.gh_env(),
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
    /// print each pull request's line when it is known (text output; `--json` prints at the end)
    lines: bool,
    /// this repository's landing records (`<state>/landed`, and those this run proved): the only
    /// thing that makes a pull request landed. One `Land` is one repository, so a number keys it
    landings: Vec<Landing>,
    /// the run's record (`cake runs` reads it)
    rec: std::rc::Rc<Recorder>,
    /// who signs (`--signer`)
    signer: Signer,
    /// the account gh acts as, with `--signer github` (GitHub signs as it)
    viewer: String,
    /// cake's own signature check, with Bobby's key pinned (main.rs)
    verifier: signed_by::Verifier,
    /// the commits this run made and checked itself (signed and verified, or made by GitHub and
    /// held to the built tree and parent)
    made_here: BTreeSet<String>,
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

    /// One pull request's line, on stdout, as soon as it is known.
    fn tell(&self, o: &Outcome) {
        if self.lines {
            crate::out(&format!("{}\n", o.line()));
        }
    }

    /// Step 1's judgement of what GitHub says. `Ok(true)`: it already landed on the trunk.
    /// A pull request merged into any other branch has not landed, and stops; so does one
    /// merged on the trunk that is not proven landed ([`Land::proven_merged`]). An open one must
    /// be landable, and at the head the queue names for it when the queue names one (that head,
    /// or a commit this state directory signed in its place).
    fn admit(&mut self, o: &Outcome, view: &View) -> std::result::Result<bool, Stop> {
        if view.merged {
            if view.base != self.trunk {
                return Err(stopped(format!(
                    "it was merged into {}, not into {}",
                    view.base, self.trunk
                )));
            }
            self.proven_merged(o, view)?;
            return Ok(true);
        }
        self.landable(view)?;
        if let Some(queued) = &o.queued_head
            && !is_queued_head(&self.records, o.number, &view.head, queued)
        {
            return Err(stopped(format!(
                "the head moved since it was queued: it is {} now, and the queue names {}",
                short(&view.head),
                short(queued)
            )));
        }
        Ok(false)
    }

    /// A pull request GitHub says was merged on the trunk counts as landed only when the merge is
    /// this landing's approved head, proven here, never on GitHub's word or its timeline: the
    /// merged head is a commit this state directory signed for it (and, when the queue names a
    /// head, signed in that head's place); the commit it became has one parent, on the trunk;
    /// and its tree is that head's change merged onto that parent, exactly. Anything else (a
    /// merge by another writer, at another head, or a commit whose tree differs) stops, and is
    /// not recorded or reported as landed. A proven one is recorded (`<state>/landed`).
    fn proven_merged(&mut self, o: &Outcome, view: &View) -> std::result::Result<(), Stop> {
        let n = o.number;
        let commit = view.merge_commit.to_ascii_lowercase();
        if self
            .landings
            .iter()
            .any(|l| l.pr == n && l.signed == view.head && l.commit == commit)
        {
            return Ok(());
        }
        let not = |why: String| {
            stopped(format!(
                "GitHub says it was merged at {} as {}, but {why}: it is not recorded as landed, and nothing is done to it",
                short(&view.head),
                if commit.is_empty() { "no commit".to_string() } else { short(&commit) }
            ))
        };
        if !self.records.iter().any(|r| r.pr == n && r.signed == view.head) {
            return Err(not(
                "that head is not a commit this landing signed for it (merged by another writer, or at another head)".to_string(),
            ));
        }
        if let Some(queued) = &o.queued_head
            && !is_queued_head(&self.records, n, &view.head, queued)
        {
            return Err(not(format!(
                "that head was not signed in place of the queued {}",
                short(queued)
            )));
        }
        if !trunk::is_commit_id(&commit) {
            return Err(not("GitHub names no commit it became".to_string()));
        }
        let tip = self.git.fetch_trunk(&self.trunk)?;
        self.git.fetch_commit(&view.head)?;
        if !self.git.has(&commit) {
            return Err(not(format!("that commit is not on {}", self.trunk)));
        }
        // the parents their own rehashed bytes name: grafts and replace refs play no part
        let landed = signed_by::parts(&self.git.0, &commit)?;
        let parents = &landed.parents;
        let signed_on = signed_by::parts(&self.git.0, &view.head)?.parents;
        if parents.len() != 1 || signed_on.len() != 1 {
            return Err(not("that commit or the signed head has not exactly one parent".to_string()));
        }
        if !self.git.is_ancestor(&commit, &tip)? {
            return Err(not(format!("that commit is not on {}", self.trunk)));
        }
        let expected = match self.git.merge_tree(&signed_on[0], &parents[0], &view.head)? {
            Merged::Clean(t) => t,
            Merged::Conflict(_) => {
                return Err(not("the signed head does not go cleanly onto that commit's parent".to_string()));
            }
        };
        if landed.tree != expected {
            return Err(not(
                "that commit's tree is not the signed head's change on its parent".to_string(),
            ));
        }
        self.record_landing(n, &view.head, &commit)
            .map_err(|e| stopped(format!("{e:#}")))?;
        Ok(())
    }

    /// Append a proven landing to `<state>/landed` (synced) and to this run's list.
    fn record_landing(&mut self, n: u64, signed: &str, commit: &str) -> Result<()> {
        append_text(
            &self.state.join("landed"),
            &format!("{} {n} {signed} {commit}", self.hub.repo),
        )?;
        self.landings.push(Landing {
            pr: n,
            signed: signed.to_string(),
            commit: commit.to_string(),
        });
        Ok(())
    }

    /// Has pull request `m`, stacked on at its head `original`, landed on the trunk as `onto` has
    /// it? Only a landing record says so (GitHub's `merged` is not read here): one for `m` whose
    /// signed head this state directory signed in `original`'s place, and whose landing commit is
    /// in `onto`'s history.
    fn landed_on_trunk(&self, m: u64, original: &str, onto: &str) -> Result<bool> {
        for l in self.landings.iter().filter(|l| l.pr == m) {
            if is_queued_head(&self.records, m, &l.signed, original)
                && self.git.has(&l.commit)
                && self.git.is_ancestor(&l.commit, onto)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The files a squash of `tree` onto `onto` changes that the pull request itself (`base` to
    /// `head`) does not: none, or the squash would carry something that is not its change.
    fn squash_extras(&self, onto: &str, tree: &str, base: &str, head: &str) -> Result<Vec<String>> {
        let squash = self.git.ok(&["diff", "--no-renames", "--name-only", onto, tree])?;
        let own = self.git.ok(&["diff", "--no-renames", "--name-only", base, head])?;
        Ok(files_outside(&squash, &own))
    }

    /// A pull request whose base is not the trunk may be landed only as the child of a pull
    /// request that landed (or lands earlier in this queue): the one its tree was built
    /// against must be the one whose branch is its base. Anything else would put the base
    /// branch's change on the trunk under this pull request's name.
    fn base_is_sound(&self, view: &View, built: &Built) -> std::result::Result<(), Stop> {
        if view.base == self.trunk {
            return Ok(());
        }
        let parent_branch = match built.stacked_on {
            Some(m) => self.hub.view(m)?.branch,
            None => String::new(),
        };
        if parent_branch != view.base {
            return Err(stopped(format!(
                "its base is {}, which this run does not know as landed and is not earlier in this queue: land that first or put it before this one; if it was landed by the old landing script, add --heads-from with that script's record, or let GitHub re-point this pull request to the trunk and run again",
                view.base
            )));
        }
        Ok(())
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
        if self.signer == Signer::GitHub && !view.author.eq_ignore_ascii_case(&self.viewer) {
            return Err(stopped(format!(
                "it was opened by {}, and --signer github has GitHub sign as {}: it signs only that account's own pull requests",
                if view.author.is_empty() { "nobody GitHub names" } else { view.author.as_str() },
                self.viewer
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
            eprintln!(
                "{}: GitHub does not show it as verified yet ({reason}); read {} of 3",
                short(sha),
                i + 1
            );
        }
        (false, reason)
    }

    /// Is `head` this landing's own commit, by cake's own finding? `--signer git`: Bobby's pinned
    /// key signed the commit object in the clone (GitHub's `verified` plays no part).
    /// `--signer github`: this very run asked GitHub for it and checked its tree and parent
    /// (`made_here`). That is no signature of Bobby's and is never counted as one: GitHub signs
    /// as the account gh acts as, and a commit an earlier run had GitHub make is made again.
    fn own_commit(&self, n: u64, head: &str) -> bool {
        match self.signer {
            Signer::Git => match self.verifier.verify(&self.git.0, head) {
                Ok(_) => true,
                Err(e) => {
                    eprintln!(
                        "{n}: its head {} is recorded as signed here, but {e:#}; it is signed again",
                        short(head)
                    );
                    false
                }
            },
            Signer::GitHub => self.made_here.contains(head),
        }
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
        // the parents its own rehashed bytes name: grafts and replace refs play no part
        let parents = signed_by::parts(&self.git.0, head)?.parents;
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
            own_commit: true,
            verified: true,
        };
        // the signature is checked here, on the object, only for a head that fits otherwise
        if standing(&facts, self.strict) != Standing::Current {
            return Ok(not(""));
        }
        facts.own_commit = self.own_commit(n, head);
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
        landed: &dyn Fn(u64, &str) -> Result<bool>,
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
            if !landed(m, &original)? {
                return Err(stopped(format!(
                    "it stands on pull request {m}, which has not landed on {trunk}: land {m} first (put it earlier in the queue)"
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
        let extras = self.squash_extras(onto, &tree, &base, head)?;
        if !extras.is_empty() {
            return Err(stopped(format!(
                "its squash onto {trunk} would change files its own change does not touch: {}",
                extras.join(", ")
            )));
        }
        if self.signer == Signer::GitHub {
            github_changes(&self.git_diff_tree(onto, &tree)?).map_err(|why| {
                stopped(format!(
                    "--signer github cannot make this commit: {why}; land it with --signer git"
                ))
            })?;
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
        Ok(message(title, &bullets))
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
        std::fs::write(&file, &text)
            .map_err(|e| acting(format!("cannot write {}: {e}", file.display())))?;
        self.rec.at(n, runs::SIGNING);
        let signed = match self.signer {
            Signer::Git => {
                eprintln!("{n}: signing one commit (your own git signing key)");
                self.git.sign(&built.tree, onto, &file, &self.verifier)
            }
            Signer::GitHub => {
                eprintln!("{n}: GitHub makes and signs one commit (as {})", self.viewer);
                self.github_commit(n, &built.tree, onto, &text)
            }
        }
        .map_err(|e| {
            acting(format!(
                "the commit was not signed ({e:#}); nothing was pushed"
            ))
        })?;
        self.made_here.insert(signed.clone());
        // on disk before the push: a run that dies here knows the commit as its own
        self.git
            .keep("signed", &signed)
            .and_then(|()| {
                append_text(
                    &self.state.join("heads"),
                    &format!("{} {n} {head} {signed}", self.hub.repo),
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
            let moved = self.git.branch_moved(&view.branch, head);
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
        self.rec.phase(runs::PUSHED);
        eprintln!("{n}: sent {} to {}", short(&signed), view.branch);
        Ok(signed)
    }

    /// `git diff-tree -r -z --no-renames old new`, as git wrote it.
    fn git_diff_tree(&self, old: &str, new: &str) -> std::result::Result<Vec<u8>, Stop> {
        let o = self
            .git
            .raw(&["diff-tree", "-r", "-z", "--no-renames", old, new])
            .map_err(Stop::from)?;
        if !o.status.success() {
            return Err(stopped(format!(
                "git diff-tree {} {}: {}",
                short(old),
                short(new),
                String::from_utf8_lossy(&o.stderr).trim()
            )));
        }
        Ok(o.stdout)
    }

    /// Step 5 with `--signer github`: GitHub makes the commit of `tree` on `parent` and signs it
    /// as the account gh acts as. It is made on a scratch branch at `parent` (a pull request's
    /// branch cannot pass through the trunk's tip: GitHub closes a pull request with no commits),
    /// fetched, and held to the built tree and its one parent (checked here, on the object), all
    /// before the scratch branch is deleted again, whatever happened. GitHub's `verified` is read
    /// too, and can only refuse: the signature is GitHub's own, not a key of Bobby's, and the
    /// commit counts as this run's only because this run made it and checked it. The commit.
    fn github_commit(&self, n: u64, tree: &str, parent: &str, message: &str) -> Result<String> {
        let changes = github_changes(
            &self
                .git_diff_tree(parent, tree)
                .map_err(|s| anyhow::anyhow!(s.detail))?,
        )
        .map_err(|why| anyhow::anyhow!("GitHub cannot make this commit: {why}"))?;
        let mut adds = vec![];
        let mut dels = vec![];
        for c in changes {
            match c.blob {
                Some(blob) => {
                    let o = self.git.raw(&["cat-file", "blob", &blob])?;
                    if !o.status.success() {
                        bail!("git cat-file blob {blob} (for {}) failed", c.path);
                    }
                    adds.push((c.path, base64(&o.stdout)));
                }
                None => dels.push(c.path),
            }
        }
        let scratch = format!("cake-land/github-sign/{n}-{}", short(parent));
        let refs = format!("/repos/{}/git/refs", self.hub.repo);
        let gone = format!("{refs}/heads/{scratch}");
        // a scratch branch a killed run left behind is not this run's to build on
        let _ = self.hub.send("DELETE", gone.clone(), Value::Null);
        let (st, v) = self.hub.send(
            "POST",
            refs,
            json!({ "ref": format!("refs/heads/{scratch}"), "sha": parent }),
        )?;
        if st >= 300 {
            bail!(
                "the scratch branch {scratch} could not be made (HTTP {st}: {})",
                said(&v)
            );
        }
        let made = self.commit_on_scratch(&scratch, tree, parent, message, &adds, &dels);
        match self.hub.send("DELETE", gone, Value::Null) {
            Ok((st, _)) if st < 300 => {}
            Ok((st, v)) => eprintln!(
                "{n}: the scratch branch {scratch} was not deleted (HTTP {st}: {}); delete it by hand",
                said(&v)
            ),
            Err(e) => eprintln!(
                "{n}: the scratch branch {scratch} was not deleted ({e:#}); delete it by hand"
            ),
        }
        made
    }

    fn commit_on_scratch(
        &self,
        scratch: &str,
        tree: &str,
        parent: &str,
        message: &str,
        adds: &[(String, String)],
        dels: &[String],
    ) -> Result<String> {
        let (st, v) = self.hub.send(
            "POST",
            "/graphql".to_string(),
            commit_on_branch(&self.hub.repo, scratch, parent, message, adds, dels),
        )?;
        let oid = v
            .pointer("/data/createCommitOnBranch/commit/oid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if st >= 300 || v.get("errors").is_some_and(|e| !e.is_null()) || !trunk::is_commit_id(&oid) {
            bail!("GitHub made no commit (HTTP {st}: {v})");
        }
        self.git.fetch_commit(&oid)?;
        // the commit is read and hashed here, never taken as GitHub or git describes it
        let made = signed_by::parts(&self.git.0, &oid)
            .with_context(|| format!("read the commit GitHub made, {}", short(&oid)))?;
        held_to(&made, &oid, tree, parent)
            .context("GitHub did not make the commit asked for")?;
        let (verified, reason) = self.verified(&oid);
        if !verified {
            bail!(
                "GitHub does not show the commit it made, {}, as verified ({reason})",
                short(&oid)
            );
        }
        Ok(oid)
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
        self.rec.at(n, runs::WAITING_CHECKS);
        eprintln!("{n}: waiting for the checks of {}", short(sha));
        let path = format!("/repos/{}/commits/{sha}/check-runs", self.hub.repo);
        // the CI doorbell, subscribed before the first read (doorbell.rs); without it, every 20 s
        let mut bell = match crate::doorbell::path(&self.git.1.home)
            .ok_or_else(|| "none named".to_string())
            .and_then(|p| crate::doorbell::Doorbell::subscribe(&p, &self.hub.repo, sha))
        {
            Ok(b) => {
                eprintln!("{n}: reading the checks on each CI event for {} (hooks-edge's doorbell)", short(sha));
                Some(b)
            }
            Err(e) => {
                eprintln!("{n}: no CI doorbell ({e}); reading the checks every {SETTLE_SECS} s");
                None
            }
        };
        // a cancelled run's annotation, read once per run: was it its job's timeout?
        let mut timed_out: BTreeMap<i64, bool> = BTreeMap::new();
        let done = wait_checks_noting(
            &mut || {
                let v = cake_gh::land::check_runs(&mut |p: &str| self.hub.get(p), &path)
                    .map_err(|e| format!("{e:#}"))?;
                let mut runs = newest_runs(&v).map_err(|e| format!("{e:#}"))?;
                for (id, name) in cancelled_with_annotations(&v) {
                    let t = *timed_out.entry(id).or_insert_with(|| {
                        self.hub
                            .get(&format!("/repos/{}/check-runs/{id}/annotations", self.hub.repo))
                            .is_ok_and(|a| is_job_timeout(&a))
                    });
                    if t {
                        for r in runs.iter_mut().filter(|r| r.name == name) {
                            r.conclusion = TIMEOUT_CANCELLED.to_string();
                        }
                    }
                }
                Ok(runs)
            },
            &self.required,
            &mut |secs: u64| {
                if let Some(b) = bell.as_mut().filter(|b| b.open()) {
                    return b.wait(secs);
                }
                if bell.take().is_some() {
                    eprintln!("{n}: the CI doorbell hung up; reading the checks every {SETTLE_SECS} s");
                }
                let s = secs.min(SETTLE_SECS);
                self.sleeper.sleep(s);
                s
            },
            &mut |line: String| {
                eprintln!("{n}: {line}");
                self.rec.touch();
            },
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
        self.rec.at(n, runs::WAITING_MERGE);
        let mut last = String::new();
        for i in 0..=30u64 {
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
            // a line a minute at least (each pass is 20 seconds), and at once for a failed read
            if i % 3 == 0 || last.starts_with("it could not be read") {
                eprintln!(
                    "{n}: waiting for GitHub to say it can merge, {} min elapsed ({last})",
                    i / 3
                );
            }
            self.rec.touch();
            self.sleeper.sleep(20);
        }
        Err(stopped(format!(
            "{last} after 10 minutes. It is not merged; the signed commit stays on its branch"
        )))
    }

    /// Step 7: one squash merge of exactly `sha`, then wait until GitHub says it is merged.
    /// Gives the commit the merge reply says it became, when it says one.
    fn merge(&self, n: u64, sha: &str) -> std::result::Result<Option<String>, Stop> {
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
        let became = v["sha"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .filter(|s| trunk::is_commit_id(s));
        self.rec.phase(runs::WAITING_MERGE);
        for i in 0..=30u64 {
            if i > 0 {
                self.sleeper.sleep(10);
            }
            match self.hub.merged(n) {
                Ok(true) => return Ok(became),
                Ok(false) => {
                    // a line a minute at least (each pass is 10 seconds)
                    if i % 6 == 0 {
                        eprintln!(
                            "{n}: waiting for GitHub to show it as merged, {} min elapsed",
                            i / 6
                        );
                        self.rec.touch();
                    }
                }
                Err(e) => {
                    eprintln!(
                        "{n}: could not ask whether it is merged ({e:#}); {} min elapsed",
                        i / 6
                    );
                    self.rec.touch();
                }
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
        // every queued pull request's head is noted before any is built, so a child queued
        // before its parent (even one whose base is already the trunk) is seen as standing on
        // it, and stops, instead of carrying the parent's change under its own title. A view
        // that cannot be read here is read again, and said, when its turn comes.
        for e in &queue.prs {
            match self.hub.view(e.number) {
                Ok(v) if v.state == "open" => self.note(e.number, &v.head),
                Ok(_) => {}
                Err(err) => eprintln!(
                    "{}: GitHub's answer could not be read yet ({err:#}); it is read again when its turn comes",
                    e.number
                ),
            }
        }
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
            if !halted {
                self.rec.at(e.number, runs::READING);
            }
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
            if o.state == ALREADY_LANDED {
                self.rec.skipped();
            } else if !apply && o.state != NOT_REACHED {
                self.rec.at(e.number, runs::CHECKED_DRY);
            }
            // a dry run is this pass alone: each line is known here
            if !apply {
                self.tell(&o);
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
        if self.admit(o, &view)? {
            o.state = ALREADY_LANDED.to_string();
            return Ok(());
        }
        self.git.fetch_commit(&view.head)?;
        // step 3, on the simulated trunk
        let stood = self.stood(n, &view.head, sim)?;
        match stood.standing {
            Standing::Current => {
                let tree = stood.tree.unwrap_or_default();
                self.current_is_own_change(n, &view.head, sim, &tree)?;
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
        let on = sim.clone();
        let built = self.build(n, &view.head, &on, &|m: u64, original: &str| -> Result<bool> {
            Ok(pretend.contains(&m) || self.landed_on_trunk(m, original, &on)?)
        })?;
        o.stacked_on = built.stacked_on;
        // a base that is not the trunk must be the branch of the pull request it stands on
        self.base_is_sound(&view, &built)?;
        let mut parent_waits = None;
        if let Some(m) = built.stacked_on
            && !self.landed_on_trunk(m, &built.base, today)?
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
                self.build(n, &view.head, today, &|m: u64, original: &str| -> Result<bool> {
                    self.landed_on_trunk(m, original, today)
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
                                // the first commit signed ahead proves the key before the
                                // others are signed and their branches rewritten
                                if prepared.is_empty() {
                                    let (verified, reason) = self.verified(&s);
                                    if !verified {
                                        return Err(acting(format!(
                                            "GitHub does not show the first signed commit {} as verified ({reason}): the signing key is not registered for commit signing on the account. Only this one branch was rewritten, and nothing else was signed",
                                            short(&s)
                                        )));
                                    }
                                }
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
        self.rec.at(n, runs::READING);
        let view = self.hub.view(n)?;
        if o.head.is_empty() {
            o.fill(&view);
        }
        if self.admit(o, &view)? {
            o.state = ALREADY_LANDED.to_string();
            self.rec.skipped();
            return Ok(());
        }
        let tip = self.git.fetch_trunk(&self.trunk)?;
        // what this run pushed is the head, whatever GitHub's pull request shows a moment later
        let candidate = match prepared {
            Some(s) => s.to_string(),
            None => view.head.clone(),
        };
        self.git.fetch_commit(&candidate)?;
        let stood = self.stood(n, &candidate, &tip)?;
        // the tree the landing must become on `tip`, the base it is built and checked on: the
        // one built here from the approved head, and nothing GitHub says
        let (new, expected) = match stood.standing {
            Standing::Current => {
                let tree = stood.tree.clone().unwrap_or_default();
                self.current_is_own_change(n, &candidate, &tip, &tree)?;
                eprintln!(
                    "{n}: its head {} is already one signed commit on {}; not signing again",
                    short(&candidate),
                    self.trunk
                );
                (candidate.clone(), tree)
            }
            Standing::Unverified => return Err(unverified(&candidate, &stood.reason)),
            Standing::NotCurrent => {
                let built = self.build(n, &candidate, &tip, &|m: u64, original: &str| -> Result<bool> {
                    self.landed_on_trunk(m, original, &tip)
                })?;
                o.stacked_on = built.stacked_on;
                self.base_is_sound(&view, &built)?;
                o.detail = built.stat.clone();
                let s = self.sign_and_push(n, &view, &candidate, &tip, &built)?;
                o.signed_head = Some(s.clone());
                let (verified, reason) = self.verified(&s);
                if !verified {
                    return Err(unverified(&s, &reason));
                }
                (s, built.tree)
            }
        };
        o.signed_head = Some(new.clone());
        self.repoint(n, &view)?;
        self.wait_for_checks(n, &new)?;
        let again = self.hub.view(n)?;
        if again.draft {
            self.mark_ready(n, &again)?;
            eprintln!("{n}: waiting 15 seconds for GitHub to start the checks of the ready pull request");
            self.sleeper.sleep(15);
            self.wait_for_checks(n, &new)?;
        }
        self.wait_mergeable(n, &new)?;
        // one more reading, for a check that started while GitHub was deciding
        self.wait_for_checks(n, &new)?;
        // the merge goes where the pull request points: read that once more
        let last = self.hub.view(n)?;
        if last.base != self.trunk {
            return Err(stopped(format!(
                "its base is {} just before the merge, not {}. It is not merged; the signed commit stays on its branch",
                last.base, self.trunk
            )));
        }
        // the base and the head together: the trunk must still be at the tip the head was built
        // and checked on, or the squash would land on a base nobody checked. No retry: the next
        // run builds on the new tip.
        let now = self.git.fetch_trunk(&self.trunk)?;
        if now != tip {
            return Err(stopped(format!(
                "{} moved from {} to {} while it was checked on {}: it is not merged; the signed commit stays on its branch, and the next run builds it on the new tip",
                self.trunk,
                short(&tip),
                short(&now),
                short(&tip)
            )));
        }
        let reply = self.merge(n, &new)?;
        let became = match reply {
            Some(b) => b,
            None => self.hub.view(n)?.merge_commit.to_ascii_lowercase(),
        };
        // proven, not told: the commit the merge made has the pinned tip as its one parent, is
        // on the trunk, and holds exactly the tree built here
        if let Err(why) = self.landing_is(&became, &tip, &expected) {
            self.audit_after(n, "merged-differs", &o.head, &new, &why);
            return Err(acting(format!(
                "GitHub merged it, but {why}: it is not recorded as landed; look at {} by hand, and nothing after it is tried",
                self.trunk
            )));
        }
        self.record_landing(n, &new, &became).map_err(|e| {
            acting(format!(
                "it landed as {}, but the landing record could not be written ({e:#})",
                short(&became)
            ))
        })?;
        o.state = LANDED.to_string();
        self.rec.landed();
        self.audit_after(n, "merged", &o.head, &new, &became);
        eprintln!("{n}: landed on {} as {}", self.trunk, short(&became));
        Ok(())
    }

    /// Is `became` the landing of exactly `expected` on `tip`? Err says what is not so.
    fn landing_is(&self, became: &str, tip: &str, expected: &str) -> std::result::Result<(), String> {
        if !trunk::is_commit_id(became) {
            return Err("GitHub names no commit it became".to_string());
        }
        let after = self.git.fetch_trunk(&self.trunk).map_err(|e| format!("{e:#}"))?;
        if !self.git.has(became) {
            self.git.fetch_commit(became).map_err(|e| format!("{e:#}"))?;
        }
        // read from its own rehashed bytes, never as git or GitHub reports it
        let made = signed_by::parts(&self.git.0, became).map_err(|e| format!("{e:#}"))?;
        let parents = made.parents;
        if parents != [tip.to_string()] {
            return Err(format!(
                "the commit it became, {}, does not stand on {} alone (its parents: {})",
                short(became),
                short(tip),
                parents.iter().map(|p| short(p)).collect::<Vec<_>>().join(", ")
            ));
        }
        if !self.git.is_ancestor(became, &after).map_err(|e| format!("{e:#}"))? {
            return Err(format!("the commit it became, {}, is not on {}", short(became), self.trunk));
        }
        let tree = made.tree;
        if tree != expected {
            return Err(format!(
                "the commit it became, {}, holds tree {}, not the tree {} built from the approved head",
                short(became),
                short(&tree),
                short(expected)
            ));
        }
        Ok(())
    }

    /// A head already signed and current: its squash onto `onto` (`tree`) must change only
    /// what the head itself changes on its own parent.
    fn current_is_own_change(&self, n: u64, head: &str, onto: &str, tree: &str) -> std::result::Result<(), Stop> {
        let parent = signed_by::parts(&self.git.0, head)?.parents.into_iter().next().unwrap_or_default();
        let extras = self.squash_extras(onto, tree, &parent, head)?;
        if !extras.is_empty() {
            return Err(stopped(format!(
                "its squash onto {} (signed for {n}) would change files its own change does not touch: {}",
                self.trunk,
                extras.join(", ")
            )));
        }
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
            } else if o.state != ALREADY_LANDED
                && let Err(stop) = self.land_one(o, ahead.map(String::as_str))
            {
                o.state = stop.state.to_string();
                o.detail = stop.detail;
                halted = true;
            }
            // its line is known now: said at once, not at the end of an hour of waiting
            self.tell(o);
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
pub fn run(args: &[String], verifier: signed_by::Verifier, tools: Tools) -> Result<bool> {
    let rec = std::rc::Rc::new(Recorder::new(args.iter().any(|a| a == "--apply")));
    // a panic still ends the record ("stopped"), then goes on as a panic
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_recorded(args, &rec, verifier, tools)
    })) {
        Ok(result) => result,
        Err(panic) => {
            rec.finish(&Err(anyhow::anyhow!("cake panicked (see its stderr)")));
            std::panic::resume_unwind(panic);
        }
    };
    rec.finish(&result);
    result
}

/// The queue the words name: `--queue FILE`, or `--github-repo` with `--prs`.
fn load_queue(args: &[String]) -> Result<Queue> {
    let has = |f: &str| args.iter().any(|a| a == f);
    match (has("--queue"), has("--prs")) {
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
            Ok(q)
        }
        (false, true) => {
            if !has("--github-repo") {
                bail!("{USAGE}");
            }
            parse_prs(
                &crate::arg(args, "--github-repo", ""),
                &crate::arg(args, "--prs", ""),
            )
        }
        (false, false) => bail!("{USAGE}"),
    }
}

/// `cake land ... --apply --detach`: refused without `--apply` (a dry run is quick and stays in
/// the foreground) and while another run is live on the repo; otherwise the run starts again, by
/// itself, in a session of its own (runs.rs), and this returns at once.
pub fn detach(args: &[String]) -> Result<()> {
    if !args.iter().any(|a| a == "--apply") {
        bail!(
            "--detach needs --apply: a dry run is quick and stays in the foreground; nothing was done"
        );
    }
    for f in ["--queue", "--prs", "--github-repo"] {
        crate::valued(args, f)?;
    }
    let queue = load_queue(args)?;
    runs::refuse_if_live(&queue.repo)?;
    // only a check, for an early message: let go at once, as the detached run takes the lock
    drop(runs::lock_repo(&queue.repo)?);
    runs::start_detached()
}

fn run_recorded(
    args: &[String],
    rec: &std::rc::Rc<Recorder>,
    verifier: signed_by::Verifier,
    tools: Tools,
) -> Result<bool> {
    let has = |f: &str| args.iter().any(|a| a == f);
    for f in [
        "--queue",
        "--prs",
        "--github-repo",
        "--github",
        "--state",
        "--heads-from",
        "--signer",
    ] {
        crate::valued(args, f)?;
    }
    let signer = signer_of(&crate::arg(args, "--signer", "git"))?;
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
    let mut queue = load_queue(args)?;
    if has("--at") {
        pin_heads(&mut queue, &crate::arg(args, "--at", ""))?;
    }
    let apply = has("--apply");
    // one live run per repo, whoever started it: refused before the run has a record. The
    // repo's lock is held for the whole run, until its end is written (the record holds it), so
    // two runs that start together cannot both get past the record check (neither has written
    // its record yet), and none that starts as this one ends reads it as still running
    if apply {
        runs::refuse_if_live(&queue.repo)?;
        rec.hold(runs::lock_repo(&queue.repo)?);
    }
    // the queue is known: from here the run has a record (`cake runs`)
    rec.begin(&queue.repo, queue.prs.len());
    // GitHub is the one gh, on github.com: no other base, and no CAKE_GITHUB or CAKE_GH
    for w in args.windows(2).filter(|w| w[0] == "--github") {
        if w[1] != "gh" {
            bail!(
                "cake land talks to GitHub only through gh (--github gh), not `{}`; nothing was done",
                w[1]
            );
        }
    }
    let github = "gh".to_string();
    // the state is the account's own; another directory only in a test build
    let state = if has("--state") {
        if !cfg!(feature = "test-signers") {
            bail!("--state is for cake's own tests; a landing's state is <home>/.local/state/cake-land/<owner>/<name>; nothing was done");
        }
        PathBuf::from(crate::arg(args, "--state", ""))
    } else {
        default_state(&tools.home, &queue.repo)?
    };
    tools.credential_helper()?;
    // the signed commit is pushed to github.com: gh must read and merge there too. (gh is
    // given GH_HOST=github.com whatever this says; a caller who set another host is told.)
    if let Some(host) = other_host(&github, std::env::var("GH_HOST").ok().as_deref()) {
        bail!(
            "GH_HOST is {host}: cake land pushes to github.com, and would read the pull requests and merge on {host}. Unset GH_HOST; nothing was done"
        );
    }
    // --heads-from FILE (repeatable): the landing script's record of the heads it landed
    let mut script_heads: Vec<(u64, String)> = vec![];
    for w in args.windows(2).filter(|w| w[0] == "--heads-from") {
        let text = std::fs::read_to_string(&w[1]).with_context(|| format!("read {}", w[1]))?;
        script_heads.extend(parse_script_heads(&queue.repo, &text).with_context(|| w[1].clone())?);
    }
    std::fs::create_dir_all(&state).with_context(|| format!("create {}", state.display()))?;
    // absolute from here on: git runs inside the clone, where a relative path means another file
    let state = state
        .canonicalize()
        .with_context(|| format!("resolve {}", state.display()))?;
    // one run per state directory, a dry run included (it fetches into the clone)
    let _lock = Lock::take(&state)?;
    let hub = Hub {
        repo: queue.repo.clone(),
        tools: tools.clone(),
    };
    // the trunk is what GitHub says it is, never assumed
    let repository = hub.get(&format!("/repos/{}", queue.repo))?;
    let trunk_name = match repository["default_branch"].as_str() {
        Some(b) if !b.trim().is_empty() => b.to_string(),
        _ => bail!(
            "GitHub names no default branch for {} (GET /repos/{}); nothing was done",
            queue.repo,
            queue.repo
        ),
    };
    // GitHub signs as the account gh acts as: whose pull requests --signer github may sign
    let viewer = if signer == Signer::GitHub {
        let me = hub.get("/user")?;
        match me["login"].as_str() {
            Some(l) if !l.is_empty() => l.to_string(),
            _ => bail!("GitHub names no account for gh (GET /user); nothing was done"),
        }
    } else {
        String::new()
    };
    // before any signature: may the account gh acts as push here at all? (gh's account is also
    // the one git pushes as, through gh's credential helper)
    if apply {
        // (a JSON pointer, so this file holds no quoted git verb: the trunk guard's tripwire
        // looks for one in every source file)
        if repository.pointer("/permissions/push") != Some(&Value::Bool(true)) {
            bail!(
                "the account gh acts as may not push to {} (GitHub's permissions.push is not true), so a signed commit could not be sent: check `gh auth status`. Nothing was signed",
                queue.repo
            );
        }
    }
    // CAKE_LAND_REMOTE (read by a `test-signers` build only): the URL the clone fetches from
    // and pushes to
    let url = crate::test_env("CAKE_LAND_REMOTE")
        .map(|u| u.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("https://github.com/{}.git", queue.repo));
    let git = Git::open(&state, &url, &tools)?;
    let remote_head = git.ok(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).ok();
    let trunks = trunk::trunks_from("origin", remote_head.as_deref(), &trunk_name, &trunk_name)?;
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
        let (records, skipped) = parse_heads(&queue.repo, &std::fs::read_to_string(&heads_file)?)
            .with_context(|| heads_file.display().to_string())?;
        if skipped > 0 {
            eprintln!(
                "{}: {skipped} line(s) name another repository or none (written before records named one); they are not trusted, and nothing was migrated",
                heads_file.display()
            );
        }
        records
    } else {
        vec![]
    };
    let landed_file = state.join("landed");
    let landings = if landed_file.exists() {
        parse_landed(&queue.repo, &std::fs::read_to_string(&landed_file)?)
            .with_context(|| landed_file.display().to_string())?
    } else {
        vec![]
    };
    let mut heads: Vec<(u64, String)> =
        records.iter().map(|r| (r.pr, r.original.clone())).collect();
    heads.extend(script_heads);
    let as_json = has("--json");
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
        lines: !as_json,
        landings,
        rec: rec.clone(),
        signer,
        viewer,
        verifier,
        made_here: BTreeSet::new(),
    };
    let prs = land.go(&queue, apply, has("--one-at-a-time"))?;
    let report = Report {
        repo: queue.repo.clone(),
        trunk: trunk_name,
        why: queue.why.clone(),
        apply,
        prs,
    };
    if as_json {
        crate::out(&format!("{}\n", serde_json::to_value(&report)?));
    } else if !apply {
        // each pull request's line was printed when it was known; the last line of a dry run
        // names the exact command that acts, pinned to the heads this dry run read
        let read: Vec<(u64, String)> = report
            .prs
            .iter()
            .filter(|o| o.state != LANDED && o.state != ALREADY_LANDED)
            .map(|o| (o.number, o.head.clone()))
            .collect();
        crate::out(&format!(
            "dry run: nothing was signed, pushed or merged; to act: {}\n",
            apply_command(args, &read)
        ));
    }
    if let Some(o) = report.first_not_ok() {
        rec.hint(o.line());
    }
    Ok(report.ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    /// The squash-file guard: a squash may change only files the pull request's own change
    /// touches; any other is named, in order.
    #[test]
    fn a_squash_that_changes_a_file_outside_the_pull_request_s_own_change_is_named() {
        assert!(files_outside("a.txt\nb.txt\n", "b.txt\na.txt\nc.txt\n").is_empty());
        assert!(files_outside("", "a.txt\n").is_empty());
        assert_eq!(files_outside("a.txt\nx.txt\nd/y\n", "a.txt\n"), ["x.txt", "d/y"]);
        assert_eq!(files_outside("x.txt\n", ""), ["x.txt"]);
    }

    /// Every record is keyed by owner/name and pull request: another repository's line, or an
    /// older line that names none, is never read as this repository's.
    #[test]
    fn records_are_read_only_for_their_own_repository() {
        let text = format!("o/r 7 {A} {B}\nx/r 7 {A} {C}\no/r-x 7 {A} {C}\n7 {A} {C}\n\no/r 8 {B} {C}\n");
        let (records, skipped) = parse_heads("o/r", &text).unwrap();
        assert_eq!(
            records,
            [
                Record { pr: 7, original: A.to_string(), signed: B.to_string() },
                Record { pr: 8, original: B.to_string(), signed: C.to_string() },
            ]
        );
        assert_eq!(skipped, 3);
        assert!(parse_heads("o/r", &format!("o/r 7 {A}\n")).is_err());
        assert!(parse_heads("o/r", &format!("o 7 {A} {B}\n")).is_err());
        let landed = parse_landed("o/r", &format!("o/r 7 {B} {C}\nx/r 7 {A} {A}\n")).unwrap();
        assert_eq!(landed, [Landing { pr: 7, signed: B.to_string(), commit: C.to_string() }]);
        assert!(parse_landed("o/r", &format!("7 {B} {C}\n")).is_err());
        assert!(parse_landed("o/r", &format!("o/r 7 {B}\n")).is_err());
    }

    /// The state directory is the account's, owner and name as two directories.
    #[test]
    fn the_state_directory_is_under_the_account_home_keyed_by_owner_and_name() {
        let h = Path::new("/home/u");
        assert_eq!(default_state(h, "a-b/c").unwrap(), Path::new("/home/u/.local/state/cake-land/a-b/c"));
        assert_ne!(default_state(h, "a-b/c").unwrap(), default_state(h, "a/b-c").unwrap());
        assert!(default_state(h, "noslash").is_err());
    }

    /// git and gh children get exactly this environment, the caller's cleared.
    #[test]
    fn the_children_s_environment_is_home_path_and_the_pinned_settings_only() {
        let t = Tools {
            home: PathBuf::from("/home/u"),
            git: PathBuf::from("/nix/store/x-git/bin/git"),
            gh: PathBuf::from("/nix/store/x-gh/bin/gh"),
        };
        let keys = |e: Vec<(String, OsString)>| e.into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(keys(t.base_env()), ["HOME", "PATH", "LANG", "LC_ALL"]);
        let g = t.git_env();
        assert!(g.contains(&("GIT_CONFIG_GLOBAL".to_string(), OsString::from("/dev/null"))));
        assert!(g.contains(&("GIT_CONFIG_NOSYSTEM".to_string(), OsString::from("1"))));
        assert!(g.contains(&("PATH".to_string(), OsString::from("/usr/bin:/bin"))));
        assert!(!g.iter().any(|(_, v)| v.to_string_lossy().contains(".nix-profile")));
        let h = t.gh_env();
        assert!(h.contains(&("GH_HOST".to_string(), OsString::from("github.com"))));
        assert!(!h.iter().any(|(k, _)| k.contains("TOKEN") || k == "GH_CONFIG_DIR"));
        assert_eq!(
            t.credential_helper().unwrap(),
            "credential.https://github.com.helper=!'/nix/store/x-gh/bin/gh' auth git-credential"
        );
        let q = Tools { gh: PathBuf::from("/x/it's/gh"), ..t };
        assert!(q.credential_helper().is_err());
    }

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
                    why: Some("no card".to_string()),
                    head: None
                },
                Entry {
                    number: 217,
                    why: None,
                    head: None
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
    fn a_queue_may_name_the_head_each_pull_request_was_queued_at() {
        let q = parse_queue(&format!(
            "repo = \"o/r\"\n[[pr]]\nnumber = 7\nhead = \"{}\"\n[[pr]]\nnumber = 8\n",
            A.to_uppercase()
        ))
        .unwrap();
        assert_eq!(q.prs[0].head.as_deref(), Some(A));
        assert_eq!(q.prs[1].head, None);
        let p = parse_prs("o/r", &format!("7@{A},8")).unwrap();
        assert_eq!(p.prs, q.prs);
        // a short id or a name is not a head
        for bad in ["abc123", "main", ""] {
            let e = parse_queue(&format!("repo = \"o/r\"\n[[pr]]\nnumber = 7\nhead = \"{bad}\"\n"))
                .unwrap_err();
            assert!(format!("{e:#}").contains("not a full commit id"), "{bad:?}: {e:#}");
            assert!(parse_prs("o/r", &format!("7@{bad}")).is_err(), "{bad:?}");
        }
        // the queued head, or a commit signed in its place (also after signing again), is it
        let records = vec![
            Record {
                pr: 7,
                original: A.to_string(),
                signed: B.to_string(),
            },
            Record {
                pr: 7,
                original: B.to_string(),
                signed: C.to_string(),
            },
        ];
        assert!(is_queued_head(&records, 7, A, A));
        assert!(is_queued_head(&records, 7, B, A));
        assert!(is_queued_head(&records, 7, C, A));
        // a head nobody recorded, another pull request's record, or the wrong way round: moved
        assert!(!is_queued_head(&[], 7, B, A));
        assert!(!is_queued_head(&records, 8, B, A));
        assert!(!is_queued_head(&records, 7, A, B));
    }

    #[test]
    fn the_script_s_heads_file_is_read_as_original_heads_only() {
        assert_eq!(
            parse_script_heads("o/r", &format!("o/r 226 {A}\n\no/r 217 {B} {C}\nx/y 5 {C}\n")).unwrap(),
            [(226, A.to_string()), (217, B.to_string())]
        );
        // a line that names no repository is refused, not guessed to be this one's
        for bad in [
            format!("226 {A}\n"),
            format!("o/r 226\n"),
            format!("o/r x {A}\n"),
            format!("o/r 226 abc\n"),
        ] {
            assert!(parse_script_heads("o/r", &bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_newest_run_of_each_name_counts_and_an_unknown_conclusion_is_still_read() {
        let v = json!({ "total_count": 3, "check_runs": [
            { "id": 1, "name": "test", "status": "completed", "conclusion": "success" },
            { "id": 2, "name": "test", "status": "in_progress", "conclusion": null },
            { "id": 3, "name": "unit", "status": "completed", "conclusion": "stale" },
        ]});
        let runs = newest_runs(&v).unwrap();
        assert_eq!(
            runs,
            [run_of("test", "in_progress", ""), run_of("unit", "completed", "stale")]
        );
        // a run GitHub left reading in_progress with a conclusion is finished; one with only a
        // completed_at is still going
        let stuck = json!({ "check_runs": [
            { "id": 4, "name": "nix", "status": "in_progress", "conclusion": "success", "completed_at": "2026-12-15T10:00:00Z" },
            { "id": 5, "name": "eval", "status": "in_progress", "conclusion": null, "completed_at": "2026-12-15T10:00:00Z" },
            { "id": 6, "name": "test", "status": "queued", "conclusion": null, "completed_at": null },
        ]});
        assert_eq!(
            newest_runs(&stuck).unwrap(),
            [run_of("eval", "in_progress", ""), run_of("nix", "completed", "success"), run_of("test", "queued", "")]
        );
        assert_eq!(
            Watch::default().read(&newest_runs(&stuck).unwrap()[1..2], &[]),
            Watch::default().read(&[run_of("nix", "completed", "success")], &[])
        );
        // stale is not a pass: it stops like a failure, by name
        assert_eq!(
            Watch::default().read(&runs[1..], &[]),
            Reading::Failed("a check failed: unit=stale".to_string())
        );
        assert!(newest_runs(&json!({ "message": "API rate limit exceeded" })).is_err());
        assert!(newest_runs(&json!({ "check_runs": [{ "name": "test" }] })).is_err());
    }

    #[test]
    fn gh_must_talk_to_github_com_and_the_dry_run_names_the_command_that_acts() {
        assert_eq!(other_host("gh", None), None);
        assert_eq!(other_host("gh", Some("")), None);
        assert_eq!(other_host("gh", Some("GitHub.com")), None);
        assert_eq!(other_host("gh", Some("ghe.example.com")), Some("ghe.example.com".to_string()));
        // a loopback fakehub is not gh: GH_HOST plays no part
        assert_eq!(other_host("http://127.0.0.1:9", Some("ghe.example.com")), None);
        let args: Vec<String> = ["land", "--queue", "my queue.toml", "--state", "/tmp/s"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            apply_command(&args, &[]),
            "cake land --queue 'my queue.toml' --state /tmp/s --apply"
        );
        // the heads the dry run read are pinned; an earlier --at is replaced, and a pull request
        // with no head read is left unpinned
        let args: Vec<String> = ["land", "--github-repo", "o/r", "--prs", "7,8", "--at", "7@x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            apply_command(&args, &[(7, A.to_string()), (8, String::new())]),
            format!("cake land --github-repo o/r --prs 7,8 --at 7@{A} --apply")
        );
    }

    #[test]
    fn at_pins_heads_of_queued_pull_requests_only() {
        let mut q = parse_prs("o/r", &format!("7,8@{B}")).unwrap();
        pin_heads(&mut q, &format!("7@{A}, 8@{B}")).unwrap();
        assert_eq!(q.prs[0].head.as_deref(), Some(A));
        assert_eq!(q.prs[1].head.as_deref(), Some(B));
        for (list, says) in [
            (format!("9@{A}"), "not in the queue"),
            (format!("8@{A}"), "the queue says"),
            ("7@abc".to_string(), "not a full commit id"),
            ("7".to_string(), "N@<head commit>"),
        ] {
            let mut q = parse_prs("o/r", &format!("7,8@{B}")).unwrap();
            let e = pin_heads(&mut q, &list).unwrap_err().to_string();
            assert!(e.contains(says), "{list}: {e}");
        }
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
        // no word of a list is expanded: a glob, a range or a path is refused, never matched
        for (list, says) in [
            ("1,1", "in the queue twice"),
            ("1,x", "is not one"),
            ("", "is not one"),
            ("*", "is not one"),
            ("1,2*", "is not one"),
            ("[12]", "is not one"),
            ("1-3", "is not one"),
            ("~/prs", "is not one"),
        ] {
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
            own_commit: true,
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
            // GitHub calls it verified, but cake's own check did not find Bobby's key on it:
            // GitHub's word never makes a head current
            Facts {
                own_commit: false,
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
        for t in [0, 60, 120] {
            w.elapsed = t;
            assert_eq!(w.read(&gone, &need(&["test"])), Reading::Wait);
        }
        w.elapsed = 121;
        assert_eq!(
            w.read(&gone, &need(&["test"])),
            Reading::Failed("a check was cancelled and not run again: test".to_string())
        );
        // replaced in time: the count starts again
        let mut w = Watch::default();
        assert_eq!(w.read(&gone, &need(&["test"])), Reading::Wait);
        assert_eq!(w.next_wait(), CANCELLED_SECS + 1);
        let again = [run_of("test", "completed", "success")];
        assert_eq!(w.read(&again, &need(&["test"])), Reading::Wait);
        assert!(matches!(w.read(&again, &need(&["test"])), Reading::Passed(_)));
    }

    #[test]
    fn a_check_cancelled_by_its_job_timeout_is_not_final_until_a_re_run_concludes() {
        // home#2467: draft-gate cancelled by its 2-minute job timeout while waiting for a runner
        let timed = [run_of("eval", "completed", "success"), run_of("draft-gate", "completed", TIMEOUT_CANCELLED)];
        let mut w = Watch::default();
        for t in [0, 200, 1200] {
            w.elapsed = t;
            assert_eq!(w.read(&timed, &need(&["draft-gate"])), Reading::Wait);
        }
        // re-run and green: it lands
        let rerun = [run_of("eval", "completed", "success"), run_of("draft-gate", "completed", "success")];
        assert_eq!(w.read(&rerun, &need(&["draft-gate"])), Reading::Wait);
        assert!(matches!(w.read(&rerun, &need(&["draft-gate"])), Reading::Passed(_)));
        // never re-run: the deadline says so by name
        let mut w = Watch::default();
        w.elapsed = CHECK_SECS;
        let Reading::Failed(e) = w.read(&timed, &need(&["draft-gate"])) else { panic!() };
        assert!(e.contains("cancelled by their job timeout and not re-run: draft-gate"), "{e}");
        // a re-run that fails is a failure
        let red = [run_of("draft-gate", "completed", "failure")];
        assert!(matches!(Watch::default().read(&red, &[]), Reading::Failed(_)));
    }

    #[test]
    fn only_a_cancelled_run_with_annotations_is_asked_why_and_only_the_timeout_text_counts() {
        let v = serde_json::json!({ "check_runs": [
            { "id": 1, "name": "draft-gate", "conclusion": "cancelled", "output": { "annotations_count": 1 } },
            { "id": 2, "name": "eval", "conclusion": "cancelled", "output": { "annotations_count": 0 } },
            { "id": 3, "name": "lint", "conclusion": "success", "output": { "annotations_count": 2 } },
            { "id": 4, "name": "test", "conclusion": "cancelled", "output": { "annotations_count": 1 } },
            { "id": 5, "name": "test", "conclusion": "success", "output": { "annotations_count": 0 } },
        ]});
        assert_eq!(cancelled_with_annotations(&v), [(1, "draft-gate".to_string())]);
        let t = serde_json::json!([{ "message": "The job running on runner nix-eval-2 has exceeded the maximum execution time of 2 minutes." }]);
        assert!(is_job_timeout(&t));
        assert!(!is_job_timeout(&serde_json::json!([{ "message": "The operation was canceled." }])));
        assert!(!is_job_timeout(&serde_json::json!({})));
    }

    #[test]
    fn the_wait_for_checks_sleeps_through_the_injected_sleeper_and_gives_up_after_thirty_minutes() {
        let running = vec![run_of("test", "in_progress", "")];
        let mut slept = vec![];
        // a sleeper that waits the whole time asked: one wait to the deadline, then it gives up
        let e = wait_checks(&mut || Ok(running.clone()), &need(&["test"]), &mut |s| {
            slept.push(s);
            s
        })
        .unwrap_err();
        assert!(e.contains("did not finish in 30 minutes"), "{e}");
        assert!(e.contains("still running: test"), "{e}");
        assert_eq!(slept, [CHECK_SECS]);
        // the 20-second sleeper (no doorbell): ninety readings, as before
        let mut slept = vec![];
        wait_checks(&mut || Ok(running.clone()), &need(&["test"]), &mut |s| {
            let s = s.min(SETTLE_SECS);
            slept.push(s);
            s
        })
        .unwrap_err();
        assert_eq!(slept.len(), 90);
        // green from the start: two readings, one settle between them
        let green = vec![run_of("test", "completed", "success")];
        let mut slept = vec![];
        wait_checks(&mut || Ok(green.clone()), &need(&["test"]), &mut |s| {
            slept.push(s);
            s
        })
        .unwrap();
        assert_eq!(slept, [SETTLE_SECS]);
    }

    #[test]
    fn a_wait_for_checks_says_once_a_minute_what_it_still_waits_for() {
        // seven readings with test running and lint not reported, then green twice: 160
        // seconds of sleeps, and a line at the first and the second whole minute only
        let pending = vec![run_of("test", "in_progress", "")];
        let green = vec![
            run_of("test", "completed", "success"),
            run_of("lint", "completed", "success"),
        ];
        let mut reads = 0;
        let mut slept = 0u64;
        let mut notes: Vec<String> = vec![];
        let done = wait_checks_noting(
            &mut || {
                reads += 1;
                Ok(if reads <= 7 {
                    pending.clone()
                } else {
                    green.clone()
                })
            },
            &need(&["test", "lint"]),
            &mut |s| {
                let s = s.min(SETTLE_SECS);
                slept += s;
                s
            },
            &mut |n| notes.push(n),
        );
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(reads, 9);
        assert_eq!(slept, 160);
        assert_eq!(
            notes,
            [
                "still waiting for the checks, 1 min elapsed (pending: test; not reported: lint)",
                "still waiting for the checks, 2 min elapsed (pending: test; not reported: lint)",
            ]
        );
    }

    #[test]
    fn a_check_read_that_fails_three_times_in_a_row_stops_with_what_it_said() {
        let mut slept = vec![];
        let e = wait_checks(
            &mut || Err("GET … -> 403: API rate limit exceeded".to_string()),
            &need(&["test"]),
            &mut |s| {
                slept.push(s);
                s
            },
        )
        .unwrap_err();
        assert!(e.contains("could not be read"), "{e}");
        assert!(e.contains("API rate limit exceeded"), "{e}");
        assert_eq!(slept, [20, 20]);
        // one failed read between good ones is waited out, and the count starts again
        let green = vec![run_of("test", "completed", "success")];
        let mut reads = 0;
        let done = wait_checks(
            &mut || {
                reads += 1;
                if reads % 2 == 0 {
                    Err("a hiccup".to_string())
                } else {
                    Ok(green.clone())
                }
            },
            &need(&["test"]),
            &mut |s| s,
        );
        assert!(done.is_ok(), "{done:?}");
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
            head: None,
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
                "queued_head",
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
                        head: None,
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
        // no `(#7)`: GitHub's squash adds the number to this subject itself
        assert_eq!(message("Fix it", "- one\n- two\n"), "Fix it\n\n- one\n- two\n");
        assert_eq!(message("Fix it", ""), "Fix it\n");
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
            parse_heads("o/r", &format!("o/r 7 {A} {B}\n\no/r 8 {B} {C}\n")).unwrap().0,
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
        assert!(parse_heads("o/r", &format!("7 {A}\n")).is_err());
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
        assert_eq!(v.author, "");
        let mut opened = pr.clone();
        opened["user"] = json!({ "login": "someone" });
        assert_eq!(view_of("o/r", 7, &opened).unwrap().author, "someone");
    }

    #[test]
    fn the_signer_is_git_or_github_and_nothing_else() {
        assert_eq!(signer_of("git").unwrap(), Signer::Git);
        assert_eq!(signer_of("github").unwrap(), Signer::GitHub);
        assert!(signer_of("GitHub").is_err());
        assert!(signer_of("").is_err());
    }

    #[test]
    fn base64_is_standard_and_padded() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00, 0x10]), "//4AEA==");
    }

    /// `git diff-tree -r -z --no-renames` lines, as git writes them.
    fn diff_tree(lines: &[(&str, &str, &str, &str)]) -> Vec<u8> {
        let mut out = vec![];
        for (from, to, status, path) in lines {
            let (a, b) = (A, B);
            out.extend_from_slice(format!(":{from} {to} {a} {b} {status}\0{path}\0").as_bytes());
        }
        out
    }

    #[test]
    fn github_makes_what_it_can_make_exactly_and_nothing_under_dot_github() {
        let ok = github_changes(&diff_tree(&[
            ("000000", "100644", "A", "new.txt"),
            ("100644", "100644", "M", "a b.txt"),
            ("100755", "100755", "M", "run.sh"),
            ("100644", "000000", "D", "old.txt"),
        ]))
        .unwrap();
        assert_eq!(
            ok,
            [
                Change { path: "new.txt".into(), blob: Some(B.into()) },
                Change { path: "a b.txt".into(), blob: Some(B.into()) },
                Change { path: "run.sh".into(), blob: Some(B.into()) },
                Change { path: "old.txt".into(), blob: None },
            ]
        );
        assert!(github_changes(b"").unwrap().is_empty());
        for (line, why) in [
            (("100644", "100644", "M", ".github/workflows/ci.yml"), "under .github/"),
            (("000000", "100644", "A", ".github"), "under .github/"),
            (("000000", "100755", "A", "new.sh"), "mode 100755"),
            (("100644", "100755", "M", "run.sh"), "from mode 100644 to 100755"),
            (("000000", "120000", "A", "link"), "mode 120000"),
            (("160000", "160000", "M", "sub"), "from mode 160000"),
            (("120000", "000000", "D", "link"), "from mode 120000"),
            (("100644", "120000", "T", "a.txt"), "(T)"),
        ] {
            let e = github_changes(&diff_tree(&[line])).unwrap_err();
            assert!(e.contains(why), "{line:?}: {e}");
        }
        // a path under .github/ refuses the whole change, wherever it is
        assert!(github_changes(&diff_tree(&[
            ("100644", "100644", "M", "a.txt"),
            ("100644", "100644", "M", ".github/CODEOWNERS"),
        ]))
        .is_err());
        // a not-.github path that only starts alike is a path like any other
        assert!(github_changes(&diff_tree(&[("000000", "100644", "A", ".githubx")])).is_ok());
    }

    #[test]
    fn the_commit_request_names_the_branch_its_head_and_the_change() {
        let v = commit_on_branch(
            "o/r",
            "cake-land/github-sign/7-abc",
            A,
            "Fix it\n\n- one\n- two\n",
            &[("a.txt".to_string(), "Zm9v".to_string())],
            &["old.txt".to_string()],
        );
        assert!(v["query"].as_str().unwrap().contains("createCommitOnBranch"));
        assert_eq!(
            v["variables"],
            json!({
                "repo": "o/r",
                "branch": "cake-land/github-sign/7-abc",
                "head": A,
                "headline": "Fix it",
                "body": "- one\n- two",
                "add": [{ "path": "a.txt", "contents": "Zm9v" }],
                "del": [{ "path": "old.txt" }],
            })
        );
        let one = commit_on_branch("o/r", "b", A, "Only a title\n", &[], &[]);
        assert_eq!(one["variables"]["headline"], "Only a title");
        assert_eq!(one["variables"]["body"], "");
    }
}
