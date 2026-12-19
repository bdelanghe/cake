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
//! `--signer github` is the one other way: GitHub makes the commit itself (GraphQL
//! `createCommitOnBranch`, on a scratch branch at the trunk's tip) and signs it as the account gh
//! acts as, so no key is used at all. It signs only pull requests that account opened, and never a
//! change under `.github/` or one GitHub cannot make exactly (a new executable, a mode change, a
//! link): those stop, for `--signer git`. The commit's tree must be the one built here, or nothing
//! is pushed.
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
//! A run also writes a record, `$RUNS_DIR/<stamp>-cake-land.json`, at each step (runs.rs), which
//! `cake runs` lists; and no wait is silent: each retry, failed GitHub call and wait says so on
//! stderr, a wait at least once a minute.
//!
//! - `lock`: locked by the operating system for the run that holds this state directory, and
//!   let go when it ends, however it ends; it holds that run's pid. A second run stops before it
//!   reads anything.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use cake_core::{sign_lock, trunk};
use cake_gh::land::Run;

use crate::runs::{self, LandApproval, Recorder};

pub const LANDED: &str = "landed";
pub const ALREADY_LANDED: &str = "already-landed";
pub const WOULD_LAND: &str = "would-land";
pub const WOULD_SIGN: &str = "would-sign";
pub const SIGNED_WAITING: &str = "signed-waiting";
pub const CONFLICT: &str = "conflict";
pub const STOPPED: &str = "stopped";
pub const NOT_REACHED: &str = "not-reached";
/// Not landed, and not a verdict on the change (a check cancelled and not run again, checks that
/// did not finish in time, checks that could not be read): the order stands, and the same command
/// resumes it at the wait for checks, on the commit it already signed and pushed.
pub const PARKED: &str = "parked";
/// The outcome a final stop is recorded with in `land.jsonl` (a check failed on the change, the
/// head moved, a stop a person must read): it spends its order.
pub const SPENT: &str = "spent";

/// Whether a verdict recorded with `outcome` is final, read from the outcome and never from the
/// record's own `final`: [`LANDED`] and [`SPENT`] are, any other is not.
pub fn is_final(outcome: &str) -> bool {
    outcome == LANDED || outcome == SPENT
}

/// A commit id as a `land.jsonl` records it: exactly 40 lowercase hex digits.
pub fn recorded_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

const USAGE: &str = "usage: cake land --queue <file.toml> [--approval ID] [--lander-sha256 SHA256] [--check-ceiling N[s|m|h]] [--chitin PATH] [--apply] [--one-at-a-time] [--json] [--state DIR] [--heads-from FILE]... [--at N@HEAD,...] [--signer git|github] [--github gh]\n       cake land --github-repo owner/name --prs 218,219@<head commit> [--approval ID] [--lander-sha256 SHA256] [--check-ceiling N[s|m|h]] [--chitin PATH] [--apply] [--one-at-a-time] [--json] [--state DIR] [--heads-from FILE]... [--at N@HEAD,...] [--signer git|github] [--github gh]";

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
    /// that head exactly as the queue or the command line wrote it, not trimmed or lowercased:
    /// a parked land resumes only under the same words ([`resumes`])
    pub pin: Option<String>,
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
        let pin = e.head.clone();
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
            pin,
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
            pin: None,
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
        let (digits, head) = match word.split_once('@') {
            Some((d, h)) => (d.trim(), Some(h.to_string())),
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
            pin: None,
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

/// The lines of a `--heads-from` file, the landing script's own record: `<pr> <original head>`
/// (a third word is allowed and ignored). They say only what a later pull request may stand on:
/// no commit in such a file counts as signed by this state directory.
pub fn parse_script_heads(text: &str) -> Result<Vec<(u64, String)>> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.len(), w.first().and_then(|n| n.parse::<u64>().ok())) {
            (2 | 3, Some(pr)) if trunk::is_commit_id(w[1]) => {
                out.push((pr, w[1].to_string()));
            }
            _ => bail!(
                "line {} is not `<pr> <original head>`; nothing was done",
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

/// The exact pending intent id, never a delivered message id or an abbreviation.
fn approval_id(args: &[String], apply: bool) -> Result<Option<&str>> {
    if args.iter().any(|a| a == "--under-sign") {
        bail!("--under-sign was replaced by --approval <intent id>; nothing was done");
    }
    let mut flags = args.iter().enumerate().filter(|(_, a)| *a == "--approval");
    let Some((i, _)) = flags.next() else {
        if apply {
            bail!("cake land --apply needs --approval <the sign it carries out>; nothing was done");
        }
        return Ok(None);
    };
    let id = args.get(i + 1).map(String::as_str).unwrap_or_default();
    if id.len() != 12
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        bail!("--approval takes the full 12-hex chitin intent id in lowercase; nothing was done");
    }
    if flags.next().is_some() {
        bail!("give --approval once; nothing was done");
    }
    Ok(Some(id))
}

#[derive(Deserialize)]
struct IntentVerdict {
    id: String,
    ok: bool,
    reason: Option<String>,
    signer: Option<String>,
    text_sha256: Option<String>,
}

struct VerifiedApproval {
    identity: LandApproval,
    pins: Option<Vec<sign_lock::Pin>>,
}

/// From chitin/src/paths.ts. The text is used only if its digest matches the verifier's verdict.
fn approval_text(id: &str) -> Result<String> {
    let env = |key| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let state = env("CHITIN_STATE_DIR")
        .or_else(|| env("XDG_STATE_HOME").map(|p| p.join("chitin")))
        .or_else(|| env("HOME").map(|p| p.join(".local/state/chitin")))
        .context("cannot locate chitin's approval records")?;
    let path = state.join("approved").join(format!("{id}.json"));
    let record: Value = serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("parse {}", path.display()))?;
    if record["id"].as_str() != Some(id) {
        bail!(
            "the approval record at {} does not name {id}",
            path.display()
        );
    }
    record["frame"]["text"]
        .as_str()
        .map(str::to_string)
        .with_context(|| format!("no signed text in {}", path.display()))
}

/// Match pin lines with the sign executor's grammar. The repo must equal the validated queue
/// repo (case insensitive), the PR number is canonical decimal, and the SHA is lowercase.
fn binds_pr(text: &str, repo: &str, pr: u64, head: &str) -> bool {
    let suffix = format!("#{pr}");
    let mut matched = false;
    for line in text.split('\n') {
        let Some((name, sha)) = line.strip_prefix("pin: ").and_then(|s| s.split_once('@')) else {
            continue;
        };
        if sha.len() != 40
            || !sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            continue;
        }
        if name
            .strip_suffix(&suffix)
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
        {
            if sha != head {
                return false;
            }
            matched = true;
        }
    }
    matched
}

fn command_detail(output: &std::process::Output) -> String {
    let message = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    format!(
        "{}: {}",
        output.status,
        String::from_utf8_lossy(message).trim()
    )
}

fn verify_approval(chitin: &str, id: &str, queue: &Queue) -> Result<VerifiedApproval> {
    let (path, void) = crate::approval_void_list()?;
    crate::accept::not_void(&void, &path, id)?;

    let mut verify = Command::new(chitin);
    verify.args(["intent", "verify", id]);
    let mut subjects = Vec::with_capacity(queue.prs.len());
    for e in &queue.prs {
        let Some(head) = e.head.as_deref().filter(|h| h.len() == 40) else {
            bail!(
                "{}#{}: --approval needs a pinned 40-hex head",
                queue.repo,
                e.number
            );
        };
        subjects.push((e.number, head));
        verify.args(["--subject", &format!("git:{head}")]);
    }
    let output = verify
        .arg("--json")
        .stdin(Stdio::null())
        .output()
        .context("run chitin intent verify")?;
    let verdict: IntentVerdict = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "invalid verdict from chitin intent verify ({})",
            command_detail(&output)
        )
    })?;
    if !output.status.success() || !verdict.ok {
        let reason = verdict.reason.unwrap_or_else(|| command_detail(&output));
        let prs: Vec<String> = subjects
            .iter()
            .filter(|(_, head)| reason.contains(&format!("git:{head}")))
            .map(|(number, _)| format!("{}#{number}", queue.repo))
            .collect();
        if prs.is_empty() {
            bail!("approval {id} refused by chitin: {reason}");
        }
        bail!(
            "approval {id} refused by chitin for {}: {reason}",
            prs.join(", ")
        );
    }
    if verdict.id != id {
        bail!("chitin verified intent {}, expected {id}", verdict.id);
    }
    match verdict.signer.as_deref() {
        Some(signer) if signer == crate::approvers::BOBBY => {}
        Some(signer) => bail!("approval {id} is from {signer}; cake land needs Bobby's approval"),
        None => bail!("approval {id}: chitin's verdict names no signer; cake land needs Bobby's approval"),
    }

    let text = approval_text(id).with_context(|| format!("read signed text for approval {id}"))?;
    if verdict.text_sha256.as_deref() != Some(cake_core::pins::sha256(&text).as_str()) {
        bail!("approval {id}: the stored text does not match the text verified by chitin");
    }

    // The sign executor writes a pins record when it queues a sign; a sign cake cannot see is
    // live is not one it lands under.
    let Some(r) = sign_lock::read(id)? else {
        bail!(
            "approval {id}: no pins record for this sign, so cake cannot see that it is live; \
             the sign executor writes one when it queues the sign"
        );
    };
    match r.state.as_str() {
        "approved" | "running" => {}
        "pending" => bail!("approval {id}: not approved yet"),
        _ => bail!("approval {id}: spent or withdrawn ({})", r.state),
    }
    if r.expired {
        bail!("approval {id}: expired");
    }

    for (number, head) in subjects {
        if !binds_pr(&text, &queue.repo, number, head) {
            bail!(
                "approval {id}: signed text does not pin {}#{number} at {head}",
                queue.repo
            );
        }
        if !r.pins.iter().any(|p| {
            p.repo == sign_lock::repo_key(&queue.repo) && p.pr == Some(number) && p.head == head
        }) {
            bail!(
                "approval {id}: pins record does not pin {}#{number} at {head}",
                queue.repo
            );
        }
    }

    Ok(VerifiedApproval {
        identity: LandApproval {
            id: id.to_string(),
            signer: verdict.signer,
        },
        pins: Some(r.pins),
    })
}

fn mark_ran(chitin: &str, id: &str) -> Result<()> {
    let output = Command::new(chitin)
        .args(["pins", "mark", id, "ran"])
        .stdin(Stdio::null())
        .output()
        .context("run chitin pins mark")?;
    if !output.status.success() {
        bail!("{}", command_detail(&output));
    }
    Ok(())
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
    for word in list.split(',').filter(|w| !w.trim().is_empty()) {
        let Some((digits, head)) = word.split_once('@') else {
            bail!("--at takes N@<head commit> separated by commas, and `{word}` is not one; nothing was done");
        };
        let number: u64 = digits.trim().parse().map_err(|_| {
            anyhow::anyhow!("--at: `{digits}` is not a pull request's number; nothing was done")
        })?;
        let pin = head.to_string();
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
            Some(_) => {}
            None => {
                e.head = Some(head);
                e.pin = Some(pin);
            }
        }
    }
    Ok(())
}

/// The command that does what a dry run showed: the same words, an `--at` naming the head the
/// dry run read for each pull request still to land (so the run that acts signs only what was
/// shown), then `--apply`. A word with anything but plain characters in it is quoted for a shell.
pub fn apply_command(args: &[String], read: &[(u64, String)]) -> String {
    let quote = |word: &str| {
        if !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./,:@=+".contains(c))
        {
            word.to_string()
        } else {
            format!("'{}'", word.replace('\'', "'\\''"))
        }
    };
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
        words.push(quote(a));
    }
    let at: Vec<String> = read
        .iter()
        .filter(|(_, h)| trunk::is_commit_id(h.trim()))
        .map(|(n, h)| format!("{n}@{h}"))
        .collect();
    if !at.is_empty() {
        words.push("--at".to_string());
        words.push(quote(&at.join(",")));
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
    contains: &mut dyn FnMut(&str) -> Result<bool>,
    count: &mut dyn FnMut(&str) -> Result<u64>,
) -> Result<Option<(u64, String)>> {
    let mut best: Option<(u64, u64, String)> = None;
    for (n, h) in heads {
        if *n == pr || !contains(h)? {
            continue;
        }
        let c = count(h)?;
        if best.as_ref().is_none_or(|b| c > b.0) {
            best = Some((c, *n, h.clone()));
        }
    }
    Ok(best.map(|(_, n, h)| (n, h)))
}

/// One reading of a commit's check runs (the newest run of each name), judged.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// calm on two readings in a row: every required check reported, nothing queued or running
    Passed(String),
    Wait,
    /// a check concluded on the change: a real failure, final
    Failed(String),
    /// no verdict on the change (cancelled and not run again, or not finished in time): not final
    Parked(String),
}

/// The wait for the checks of one commit, judged on the seconds waited so far (`elapsed`, set by
/// the wait before each reading): readings come on an event (the CI doorbell) or 20 seconds apart.
#[derive(Debug)]
pub struct Watch {
    pub elapsed: u64,
    cancelled_since: Option<u64>,
    calm: u32,
    ceiling: u64,
}

const CHECK_SECS: u64 = 6 * 3600;
const MAX_CHECK_SECS: u64 = 24 * 3600;

fn parse_ceiling(raw: &str) -> Result<u64> {
    let (number, unit) = match raw.as_bytes().last() {
        Some(b's') => (&raw[..raw.len() - 1], 1),
        Some(b'm') => (&raw[..raw.len() - 1], 60),
        Some(b'h') => (&raw[..raw.len() - 1], 3600),
        _ => (raw, 1),
    };
    if number.bytes().all(|b| b.is_ascii_digit())
        && let Some(seconds) = number.parse::<u64>().ok().and_then(|n| n.checked_mul(unit))
        && (1..=MAX_CHECK_SECS).contains(&seconds)
    {
        return Ok(seconds);
    }
    bail!("invalid check ceiling {raw:?}: expected N[s|m|h] from 1s to 24h")
}

impl Default for Watch {
    fn default() -> Self {
        Self::new(CHECK_SECS)
    }
}
/// Seconds a cancelled run has to be replaced in: 2 minutes.
const CANCELLED_SECS: u64 = 120;
/// Seconds between two readings without a doorbell, and before the reading that confirms a calm one.
const SETTLE_SECS: u64 = 20;
/// A run cancelled by its job's `timeout-minutes` (cake's own word, from the run's annotation, never
/// GitHub's): not final. It waits, as a running check does, until a re-run of it concludes, or the
/// wait gives up; a timeout while waiting for a runner says nothing about the change.
pub const TIMEOUT_CANCELLED: &str = "cancelled-by-job-timeout";
/// A run that failed because its runner killed it (cake's own word, from the run's annotation
/// "Process completed with exit code 137": SIGKILL, as the runner's out-of-memory killer sends it;
/// seen on bd-ci-eval's `nix eval`). Not final, as [`TIMEOUT_CANCELLED`]: it waits for a re-run.
pub const KILLED_BY_RUNNER: &str = "killed-by-runner";
/// How many runs of one head the infrastructure may end ([`TIMEOUT_CANCELLED`],
/// [`KILLED_BY_RUNNER`]) and still be re-run: the next one is a verdict, final, so a change that
/// truly exhausts memory cannot keep an order parked. Counted in `land.jsonl` (`infra-ended`).
pub const INFRA_RERUNS: usize = 2;
/// A run the infrastructure ended once more than [`INFRA_RERUNS`] allows: a failure, final.
pub const INFRA_TOO_OFTEN: &str = "ended-by-infrastructure-too-often";

/// Ended by the infrastructure, not by the change: it waits for a re-run.
fn awaits_rerun(conclusion: &str) -> bool {
    conclusion == TIMEOUT_CANCELLED || conclusion == KILLED_BY_RUNNER
}

fn or_none(names: &[&str]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(" ")
    }
}

impl Watch {
    fn new(ceiling: u64) -> Self {
        Self {
            elapsed: 0,
            cancelled_since: None,
            calm: 0,
            ceiling,
        }
    }

    fn deadline(&self) -> String {
        format!("its checks did not finish in {} seconds", self.ceiling)
    }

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
            .filter(|r| r.status != "completed" || awaits_rerun(&r.conclusion))
            .map(|r| r.name.as_str())
            .collect();
        let (required_bad, other_bad): (Vec<_>, Vec<_>) = runs
            .iter()
            .filter(|r| {
                r.status == "completed"
                    && !matches!(
                        r.conclusion.as_str(),
                        "success" | "skipped" | "neutral" | "cancelled" | TIMEOUT_CANCELLED
                            | KILLED_BY_RUNNER
                    )
            })
            .partition(|r| required.contains(&r.name));
        let verdicts = |bad: &[&Run]| {
            bad.iter()
                .map(|r| format!("{}={}", r.name, r.conclusion))
                .collect::<Vec<_>>()
                .join(" ")
        };
        if !required_bad.is_empty() {
            return Reading::Failed(format!("a check failed: {}", verdicts(&required_bad)));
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
            self.cancelled_since.get_or_insert(self.elapsed);
            if self.elapsed >= self.ceiling {
                return Reading::Parked(format!(
                    "{}; a check was cancelled and not run again: {}",
                    self.deadline(),
                    gone.join(" ")
                ));
            }
        }
        if missing.is_empty() && pending.is_empty() && gone.is_empty() && other_bad.is_empty() {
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
        if self.elapsed >= self.ceiling {
            let timed: Vec<&str> = runs
                .iter()
                .filter(|r| r.conclusion == TIMEOUT_CANCELLED)
                .map(|r| r.name.as_str())
                .collect();
            let killed: Vec<&str> = runs
                .iter()
                .filter(|r| r.conclusion == KILLED_BY_RUNNER)
                .map(|r| r.name.as_str())
                .collect();
            return Reading::Parked(format!(
                "{} (not reported: {}; still running: {}; cancelled by their job timeout and not re-run: {}; killed by the runner and not re-run: {}; other failed checks: {})",
                self.deadline(),
                or_none(&missing),
                or_none(&pending),
                or_none(&timed),
                or_none(&killed),
                verdicts(&other_bad)
            ));
        }
        Reading::Wait
    }

    /// How long the next wait may be, at most: a calm reading is confirmed after
    /// [`SETTLE_SECS`], a cancelled run is read again when its two minutes end, and otherwise only
    /// the deadline bounds it (an event ends any wait early).
    pub fn next_wait(&self) -> u64 {
        let mut w = self.ceiling.saturating_sub(self.elapsed).max(1);
        if self.calm > 0 {
            w = w.min(SETTLE_SECS);
        }
        if let Some(since) = self
            .cancelled_since
            .filter(|s| self.elapsed <= *s + CANCELLED_SECS)
        {
            w = w.min(
                (since + CANCELLED_SECS + 1)
                    .saturating_sub(self.elapsed)
                    .max(1),
            );
        }
        w
    }
}

/// Wait until every check of one commit has passed: `read` gives the newest run of each name,
/// `sleep` waits at most that many seconds (less when a CI event comes) and gives the seconds it
/// waited. `Ok` with a summary, or `Err` with why the landing stops.
/// Why the wait for the checks ended without a pass, and whether that is final: `fin` only when a
/// check concluded on the change ([`Reading::Failed`]); a cancel, a deadline or checks that could
/// not be read leave the order standing ([`Reading::Parked`]).
#[derive(Debug, Clone, PartialEq)]
pub struct NotPassed {
    pub why: String,
    pub fin: bool,
}

pub fn wait_checks(
    read: &mut dyn FnMut() -> std::result::Result<Vec<Run>, String>,
    required: &[String],
    sleep: &mut dyn FnMut(u64) -> u64,
) -> std::result::Result<String, NotPassed> {
    wait_checks_noting(read, required, sleep, &mut |_| {}, CHECK_SECS, &mut || {
        Ok(())
    })
}

/// [`wait_checks`] that says what it is doing: `note` gets a line for every failed read (with what
/// GitHub answered), and one line a minute of waiting, naming the minutes elapsed and the checks
/// still pending or not yet reported.
pub fn wait_checks_noting(
    read: &mut dyn FnMut() -> std::result::Result<Vec<Run>, String>,
    required: &[String],
    sleep: &mut dyn FnMut(u64) -> u64,
    note: &mut dyn FnMut(String),
    ceiling: u64,
    check_head: &mut dyn FnMut() -> std::result::Result<(), NotPassed>,
) -> std::result::Result<String, NotPassed> {
    let mut watch = Watch::new(ceiling);
    // a read that fails is not "nothing has reported": after three in a row the wait stops
    // with what the read said (a rate limit, a token that expired)
    let mut unread = 0;
    // seconds slept so far, and the whole minutes already said
    let mut waited = 0u64;
    let mut said = 0u64;
    loop {
        check_head()?;
        match read() {
            Err(e) => {
                unread += 1;
                note(format!(
                    "the checks could not be read ({e}); read {unread} of 3 in a row"
                ));
                if unread >= 3 {
                    return Err(NotPassed {
                        why: format!("its checks could not be read, three times in a row ({e})"),
                        fin: false,
                    });
                }
                if waited >= ceiling {
                    return Err(NotPassed {
                        why: format!("{}; the last check read failed ({e})", watch.deadline()),
                        fin: false,
                    });
                }
                waited += sleep(SETTLE_SECS.min(ceiling - waited));
            }
            Ok(runs) => {
                unread = 0;
                watch.elapsed = waited;
                match watch.read(&runs, required) {
                    Reading::Passed(s) => return Ok(s),
                    Reading::Failed(why) => return Err(NotPassed { why, fin: true }),
                    Reading::Parked(why) => return Err(NotPassed { why, fin: false }),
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

/// The newest run of each check name that was cancelled or failed and has annotations:
/// `(id, name, conclusion)`. Only these are asked why (one GET each, once).
pub fn ended_with_annotations(v: &Value) -> Vec<(i64, String, String)> {
    let mut by: BTreeMap<String, &Value> = BTreeMap::new();
    for r in v["check_runs"].as_array().into_iter().flatten() {
        let (Some(id), Some(name)) = (r["id"].as_i64(), r["name"].as_str()) else { continue };
        if by.get(name).is_none_or(|x| x["id"].as_i64().unwrap_or(0) < id) {
            by.insert(name.to_string(), r);
        }
    }
    by.into_iter()
        .filter(|(_, r)| {
            (r["conclusion"] == "cancelled" || r["conclusion"] == "failure")
                && r["output"]["annotations_count"].as_u64().unwrap_or(0) > 0
        })
        .filter_map(|(n, r)| Some((r["id"].as_i64()?, n, r["conclusion"].as_str()?.to_string())))
        .collect()
}

/// A run's annotations say its process was killed (`exit code 137`, SIGKILL).
pub fn is_killed(annotations: &Value) -> bool {
    annotations.as_array().into_iter().flatten().any(|a| {
        a["message"].as_str().is_some_and(|m| m.contains("exit code 137"))
    })
}

/// Whether the infrastructure ended a run, and how: a cancel by its job timeout, or a failure
/// because the runner killed it. Anything else is the run's own conclusion.
pub fn infra_end(conclusion: &str, annotations: &Value) -> Option<&'static str> {
    match conclusion {
        "cancelled" if is_job_timeout(annotations) => Some(TIMEOUT_CANCELLED),
        "failure" if is_killed(annotations) => Some(KILLED_BY_RUNNER),
        _ => None,
    }
}

/// The runs of commit `sha` a `land.jsonl` records as ended by the infrastructure, each with the
/// verdict recorded with it: past [`INFRA_RERUNS`] (final) or not. The first line of a run is its
/// record; a line without `over` is judged by its place in the record (the order the runs were
/// written in), never by run id.
pub fn infra_runs_of(audit: &str, sha: &str) -> BTreeMap<i64, bool> {
    let mut out = BTreeMap::new();
    for v in audit
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["event"] == "infra-ended" && v["head"] == sha)
    {
        let Some(run) = v["run"].as_i64() else { continue };
        if out.contains_key(&run) {
            continue;
        }
        let over = v["over"].as_bool().unwrap_or(out.len() >= INFRA_RERUNS);
        out.insert(run, over);
    }
    out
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
    /// the head the queue names for it (`head = "…"`, `--prs N@…`), when it names one
    pub queued_head: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub check_waits: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumes: Option<u64>,
    #[serde(skip)]
    onto: String,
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
            check_waits: vec![],
            resumes: None,
            onto: String::new(),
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
        if matches!(self.state.as_str(), STOPPED | CONFLICT | PARKED) {
            if !self.detail.is_empty() {
                s.push(' ');
                s.push_str(&self.detail);
            }
            self.describe_waits(&mut s);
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
        self.describe_waits(&mut s);
        s
    }

    fn describe_waits(&self, line: &mut String) {
        if !self.check_waits.is_empty() {
            line.push_str(&format!(" (check waits: {})", self.check_waits.join(", ")));
        }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<LandApproval>,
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
    fn branch_head(&self, github: &str, branch: &str) -> Result<Option<String>> {
        crate::remote_refs::RemoteRefs::new("origin", github, |args| self.ok(args)).branch(branch)
    }

    fn branch_moved(&self, github: &str, branch: &str, head: &str) -> bool {
        self.branch_head(github, branch)
            .is_ok_and(|at| at.as_deref() != Some(head))
    }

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

    /// git in the clone, and nowhere else: a `GIT_DIR`, `GIT_WORK_TREE` or `GIT_INDEX_FILE` in
    /// the caller's environment would send it to another repository, so they are taken out.
    fn cmd(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(&self.0)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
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

    /// THE signature: `git commit-tree -S` of `tree` on `parent`, under the user's own git
    /// configuration. No key and no option is passed, so the key, the format and the program are
    /// the user's, and so is the touch. git's prompts go to the terminal (stdin and stderr are
    /// the caller's). An error unless git made a commit that carries a signature.
    fn sign(&self, tree: &str, parent: &str, message_file: &Path) -> Result<String> {
        let o = self.cmd()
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
    /// it spends the order (Bobby's rule: an order stands until it lands, a check fails on the
    /// change, the head moves, or the approval expires): only [`spent`] stops and a conflict are
    /// final. Any other stop leaves the order standing; a run of it again can land only the head
    /// that was pinned, restacked as [`Land::derived`] proves, after its checks pass.
    fin: bool,
    /// it came of an error (a read, a fetch, a git or GitHub call that failed), not of a
    /// judgement: what was asked is not known ([`Land::proven`] reads it as evidence unavailable)
    unread: bool,
}

fn stopped(detail: impl Into<String>) -> Stop {
    Stop {
        state: STOPPED,
        detail: detail.into(),
        acting: false,
        fin: false,
        unread: false,
    }
}

fn acting(detail: impl Into<String>) -> Stop {
    Stop {
        state: STOPPED,
        detail: detail.into(),
        acting: true,
        fin: false,
        unread: false,
    }
}

/// A stop that spends the order: a check failed on the change, the head moved, the pull request
/// was merged elsewhere, or a recorded head is not derived from the pinned one.
fn spent(detail: impl Into<String>) -> Stop {
    Stop {
        state: STOPPED,
        detail: detail.into(),
        acting: false,
        fin: true,
        unread: false,
    }
}

/// [`PARKED`]: not final; the order stands.
fn parked(detail: impl Into<String>) -> Stop {
    Stop {
        state: PARKED,
        detail: detail.into(),
        acting: false,
        fin: false,
        unread: false,
    }
}

impl From<anyhow::Error> for Stop {
    fn from(e: anyhow::Error) -> Stop {
        Stop {
            unread: true,
            ..stopped(format!("{e:#}"))
        }
    }
}

/// Why a recorded head was not proven derived from the pinned one ([`Land::derived`]).
enum Unproven {
    /// the evidence could not be read (a fetch, a git read, GitHub's word on a parent pull
    /// request): nothing is known against the head, and the order stands
    Unavailable(String),
    /// the evidence was read, and it does not hold: final
    Mismatch(String),
}

fn unavailable(e: anyhow::Error) -> Unproven {
    Unproven::Unavailable(format!("{e:#}"))
}

fn evidence(e: anyhow::Error) -> Stop {
    parked(format!("could not read landing evidence: {e:#}"))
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
    /// the commit each pull request this run merged became, from the merge reply's `sha`: a
    /// pull request read just after its merge may not show `merge_commit_sha` yet
    merged_as: BTreeMap<u64, String>,
    /// the run's record (`cake runs` reads it)
    rec: std::rc::Rc<Recorder>,
    /// the verified sign this run carries out (`--approval`): the one writer allowed on a branch it
    /// pins (`cake_core::sign_lock`)
    under: Option<String>,
    approval_signer: Option<String>,
    approval_pins: Option<Vec<sign_lock::Pin>>,
    /// who signs (`--signer`)
    signer: Signer,
    /// the account gh acts as, with `--signer github` (GitHub signs as it)
    viewer: String,
    /// `--approval ID`: the approval this run carries out, part of each order's id
    approved: Option<String>,
    check_ceiling: u64,
    /// the orders this run began an attempt at (`attempt-begun` written): order -> attempt
    begun: BTreeMap<String, u64>,
    /// the words that define this land, recorded with each attempt: a resumed parked attempt
    /// must be run with the same ones ([`resumes`])
    terms: Value,
    /// what the history of each order this run began an attempt at holds it to
    /// ([`order_history`]): order -> its words, first signed commit and `onto`, carried forward
    held: BTreeMap<String, Value>,
}

/// The order a landing carries out: pull request `pr` of `repo` at `head`, the head the queue
/// pinned (`--prs N@HEAD`, `head = "…"`), which is what was signed for, under the approval that
/// signed it (`--approval ID`), when the run names one. Derived from that natural key, never
/// minted, so every run of the same order names it alike, and a new approval of the same head is
/// a new order, with attempts of its own.
pub fn order_id(repo: &str, pr: u64, head: &str, approved: Option<&str>) -> String {
    match approved {
        Some(a) => format!("idem.is/land/{repo}/{pr}@{head}/{a}"),
        None => format!("idem.is/land/{repo}/{pr}@{head}"),
    }
}

/// The head a chain of the heads record starts at: from `head`, each commit this state directory
/// signed is replaced by the head it was signed for, back to one it did not sign. The order is
/// named by that head, so pinning the queued head or its restack names the same order.
pub fn root_of(records: &[Record], pr: u64, head: &str) -> String {
    let mut at = head;
    for _ in 0..=records.len() {
        match records.iter().find(|r| r.pr == pr && r.signed == at) {
            Some(r) => at = r.original.as_str(),
            None => break,
        }
    }
    at.to_string()
}

/// The first final attempt at `order` in a `land.jsonl`, by number: the order is spent.
pub fn spent_by(audit: &str, order: &str) -> Option<u64> {
    audit
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| {
            v["event"] == "attempt"
                && v["order"] == order
                && v["outcome"].as_str().is_some_and(is_final)
        })
        .and_then(|v| v["attempt"].as_u64())
}

/// The latest begun attempt, when it has no verdict. An authorized continuation
/// starts a new attempt and links to this one, leaving its original record intact.
pub fn unended(audit: &str, order: &str) -> Option<Value> {
    let latest = audit
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| {
            v["order"] == order && matches!(v["event"].as_str(), Some("attempt-begun" | "attempt"))
        })
        .last()?;
    (latest["event"] == "attempt-begun").then_some(latest)
}

/// The last parked or signed attempt at `order`. A refusal before an attempt began
/// does not replace its predecessor.
pub fn last_attempt(audit: &str, order: &str) -> Option<Value> {
    audit
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| {
            v["event"] == "attempt"
                && v["order"] == order
                && (v["outcome"] == PARKED
                    || v["signed_head"].as_str().is_some_and(|h| !h.is_empty()))
        })
        .last()
}

/// What every later attempt at `order` is held to, read from the order's whole history in a
/// `land.jsonl`, never from its last line: a later verdict cannot loosen it. `None` when no
/// attempt at the order has a verdict yet. Else `attempt` (the first attempt that signed, or the
/// first with a verdict when none signed), `terms` (the words recorded with the order's attempts,
/// absent when none were), `signed_head` and `onto` (the commit the first attempt that signed
/// signed, and the trunk commit it stands on; empty while none signed): what [`resumes`] asks.
///
/// `Err` names the first line that contradicts the history before it, by number (from 1), and
/// the land is refused (it fails closed): a verdict of an attempt no `attempt-begun` before it
/// began, or of one that already has a verdict; an attempt begun twice, or numbered other than
/// one after the attempt begun before it (the first is 1); any record of the order after its
/// final verdict (a refusal's own `stopped` line names no order); a signed commit or `onto` that
/// is not the first signed attempt's; words that are not those recorded with an earlier attempt;
/// an `attempt-signed` or `attempt-merging` of an attempt not begun, or already ended. Whether a
/// verdict is final is read from its outcome ([`is_final`]). Only a verdict makes its attempt the
/// first that signed; an `attempt-signed` or `attempt-begun` before one does not: a run that died
/// before its push left the pin on the branch, and the attempt that resumes it signs under the
/// same sign ([`Land::admit`]). Once one signed, every later line that names a signed commit or
/// `onto` must name its. `last`: the attempt with the latest verdict, and `last_outcome` what
/// that verdict says. `land.jsonl` is local state: a record that cannot be read as consistent
/// is not resumed, and needs a new sign.
pub fn order_history(audit: &str, order: &str) -> std::result::Result<Option<Value>, String> {
    let mut begun: BTreeSet<u64> = BTreeSet::new();
    let mut ended: BTreeSet<u64> = BTreeSet::new();
    let mut last_begun = 0u64;
    let mut fin: Option<u64> = None;
    let mut first_verdict: Option<u64> = None;
    let mut last_verdict = 0u64;
    let mut last_outcome = Value::Null;
    // (attempt, the words recorded with it)
    let mut terms: Option<(u64, Value)> = None;
    // (attempt, signed commit, onto)
    let mut signed: Option<(u64, String, String)> = None;
    for (i, l) in audit.lines().enumerate() {
        let at = i + 1;
        let Ok(v) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        if v["order"] != order {
            continue;
        }
        if let Some(f) = fin {
            return Err(format!(
                "line {at}: a record of its order after its final verdict (attempt {f})"
            ));
        }
        let n = v["attempt"].as_u64().unwrap_or(0);
        match v["event"].as_str() {
            Some("attempt-begun") => {
                if begun.contains(&n) {
                    return Err(format!(
                        "line {at}: attempt {n} at its order is begun a second time"
                    ));
                }
                if n != last_begun + 1 {
                    return Err(format!(
                        "line {at}: attempt {n} at its order is begun after attempt {last_begun}: attempts go up by exactly 1"
                    ));
                }
                begun.insert(n);
                last_begun = n;
            }
            Some("attempt") => {
                if !begun.contains(&n) {
                    return Err(format!(
                        "line {at}: a verdict of attempt {n} at its order, and no `attempt-begun` before it began that attempt"
                    ));
                }
                if !ended.insert(n) {
                    return Err(format!(
                        "line {at}: a second verdict of attempt {n} at its order"
                    ));
                }
                if v["outcome"].as_str().is_some_and(is_final) {
                    fin = Some(n);
                }
                first_verdict.get_or_insert(n);
                last_verdict = n;
                last_outcome = v["outcome"].clone();
            }
            Some(e @ ("attempt-signed" | "attempt-merging")) => {
                if !begun.contains(&n) || ended.contains(&n) {
                    return Err(format!(
                        "line {at}: `{e}` of attempt {n} at its order, which no `attempt-begun` before it began or which already has a verdict"
                    ));
                }
            }
            _ => {}
        }
        if let Some(t) = v.get("terms").filter(|t| !t.is_null()) {
            if let Some((k, was)) = &terms
                && was != t
            {
                return Err(format!(
                    "line {at}: the words recorded with attempt {n} are not those recorded with attempt {k}"
                ));
            }
            if terms.is_none() {
                terms = Some((n, t.clone()));
            }
        }
        let head = v["signed_head"].as_str().filter(|h| !h.is_empty());
        let onto = v["onto"].as_str().filter(|o| !o.is_empty());
        if let Some((k, was, stands)) = &signed {
            if let Some(h) = head
                && h != was.as_str()
            {
                return Err(format!(
                    "line {at}: attempt {n} records the signed commit {}, and attempt {k}, the first that signed, signed {}",
                    short(h),
                    short(was)
                ));
            }
            if let Some(o) = onto
                && o != stands.as_str()
            {
                let then = match stands.as_str() {
                    "" => "a trunk commit it did not record".to_string(),
                    s => short(s),
                };
                return Err(format!(
                    "line {at}: attempt {n} records `onto` {}, and attempt {k}, the first that signed, stands on {then}",
                    short(o)
                ));
            }
        } else if let Some(h) = head
            && v["event"] == "attempt"
        {
            signed = Some((n, h.to_string(), onto.unwrap_or("").to_string()));
        }
    }
    let Some(first) = first_verdict else {
        return Ok(None);
    };
    let (attempt, head, onto) = signed.unwrap_or((first, String::new(), String::new()));
    let mut held = json!({
        "attempt": attempt, "signed_head": head, "onto": onto, "last": last_verdict,
        "last_outcome": last_outcome,
    });
    if let Some((_, t)) = terms {
        held["terms"] = t;
    }
    Ok(Some(held))
}

/// What a resumed attempt must hold to of the parked one it resumes: the words that define the
/// land (`terms`: repo, the pins exactly as they were written, trunk, signer, approval) must be
/// the ones recorded with it, compared as written (no case folding, no prefix, no pin replaced by
/// the head its chain starts at); the branch must still hold exactly the commit it signed and
/// parked on; and the trunk must still be at the commit that signed commit stands on (`onto`):
/// `tip` is the trunk now. A trunk that moved would have the resume sign and push a replacement,
/// and that needs a new sign. `Err` names each difference. A parked attempt recorded without its
/// words, or with a signed commit and no trunk commit, is refused (it fails closed). `parked` is
/// what the order's whole history holds it to ([`order_history`]), whatever its last verdict was
/// (parked, stopped, anything not final): only an order with no attempt yet asks nothing.
pub fn resumes(
    parked: &Value,
    terms: &Value,
    head: &str,
    tip: &str,
) -> std::result::Result<(), String> {
    let mut differ = vec![];
    match parked["terms"].as_object() {
        Some(was) => {
            for k in ["repo", "prs", "trunk", "signer", "approved"] {
                let then = was.get(k).cloned().unwrap_or(Value::Null);
                let now = &terms[k];
                if &then != now {
                    differ.push(format!("{k} was {then} and is {now}"));
                }
            }
        }
        None => differ.push("the words it parked with were not recorded".to_string()),
    }
    let signed = parked["signed_head"].as_str().unwrap_or("");
    if !signed.is_empty() {
        if signed != head {
            differ.push(format!(
                "the branch holds {}, not the commit it parked on, {}",
                short(head),
                short(signed)
            ));
        }
        match parked["onto"].as_str().filter(|o| !o.is_empty()) {
            None => differ.push("the trunk commit it parked on was not recorded".to_string()),
            Some(onto) if onto != tip => differ.push(format!(
                "trunk moved since the land parked ({} then, {} now); this needs a new sign",
                short(onto),
                short(tip)
            )),
            Some(_) => {}
        }
    }
    if differ.is_empty() {
        Ok(())
    } else {
        Err(differ.join("; "))
    }
}

/// The words an unsigned order was begun with (`held`, from [`order_history`]) are `terms`, each
/// one a resume is held to ([`Land::check_resume`]): repo, pins, trunk, signer, approval, the
/// lander's hash and the required checks. `Err` names each difference; none recorded is one.
pub fn same_words(held: &Value, terms: &Value) -> std::result::Result<(), String> {
    let Some(was) = held["terms"].as_object() else {
        return Err("the words it was begun with were not recorded".to_string());
    };
    let differ: Vec<String> = [
        "repo",
        "prs",
        "trunk",
        "signer",
        "approved",
        "lander_sha256",
        "required",
    ]
    .iter()
    .filter_map(|k| {
        let then = was.get(*k).cloned().unwrap_or(Value::Null);
        let now = &terms[*k];
        (&then != now).then(|| format!("{k} was {then} and is {now}"))
    })
    .collect();
    if differ.is_empty() {
        Ok(())
    } else {
        Err(differ.join("; "))
    }
}

/// The outcomes a verdict is recorded with: the states a land ends an attempt in, and [`SPENT`].
pub const OUTCOMES: [&str; 10] = [
    LANDED,
    ALREADY_LANDED,
    WOULD_LAND,
    WOULD_SIGN,
    SIGNED_WAITING,
    CONFLICT,
    STOPPED,
    NOT_REACHED,
    PARKED,
    SPENT,
];

/// `v` with the fields of every object in key order: the one form cake writes a `land.jsonl`
/// record in, whatever order its fields were built in ([`write_record`]). [`audit_lines`] refuses
/// a line that is not this form of itself, byte for byte.
pub fn canonical(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, &Value> = m.iter().collect();
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(k, v)| (k.clone(), canonical(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Append `line` to a `land.jsonl`, in its canonical form ([`canonical`]): the only writer of its
/// records.
fn write_record(file: &Path, line: &Value) -> Result<()> {
    crate::wip_push::append_line(file, &canonical(line))
}

/// The fields of each record cake writes, each with its one form ([`fits`]). A record has exactly
/// these: none missing, none more. `None`: an event cake does not write.
pub fn fields_of(event: &str) -> Option<&'static [(&'static str, &'static str)]> {
    let fields: &'static [(&'static str, &'static str)] = match event {
        "attempt-begun" => &[
            ("time", "time"),
            ("repo", "repo"),
            ("pr", "number"),
            ("event", "text"),
            ("order", "text"),
            ("root", "commit"),
            ("approved", "approval or null"),
            ("approval", "sign or null"),
            ("attempt", "number"),
            ("resumes", "number or null"),
            ("head", "commit or empty"),
            ("signed_head", "commit or null"),
            ("onto", "commit or null"),
            ("terms", "terms"),
        ],
        "attempt-signed" => &[
            ("time", "time"),
            ("repo", "repo"),
            ("pr", "number"),
            ("event", "text"),
            ("order", "text"),
            ("root", "commit"),
            ("approved", "approval or null"),
            ("approval", "sign or null"),
            ("attempt", "number"),
            ("signed_head", "commit"),
        ],
        "attempt-merging" => &[
            ("time", "time"),
            ("repo", "repo"),
            ("pr", "number"),
            ("event", "text"),
            ("order", "text"),
            ("root", "commit"),
            ("approved", "approval or null"),
            ("approval", "sign or null"),
            ("attempt", "number"),
        ],
        "attempt" => &[
            ("time", "time"),
            ("repo", "repo"),
            ("pr", "number"),
            ("event", "text"),
            ("order", "text"),
            ("root", "commit"),
            ("approved", "approval or null"),
            ("approval", "sign or null"),
            ("attempt", "number"),
            ("outcome", "outcome"),
            ("resumes", "number or null"),
            ("check_waits", "list of words"),
            ("final", "yes/no"),
            ("head", "commit or null"),
            ("signed_head", "commit or null"),
            ("onto", "commit or null"),
            ("detail", "text"),
            ("terms", "terms"),
        ],
        "infra-ended" => &[
            ("time", "time"),
            ("repo", "repo"),
            ("pr", "number"),
            ("event", "text"),
            ("head", "commit"),
            ("check", "words"),
            ("run", "number"),
            ("why", "infrastructure end"),
            ("over", "yes/no"),
        ],
        // the story of a land, never read for a decision; written with an empty commit for none
        // since before attempts were recorded, so an empty one is its form here
        "signed" | "pushed" | "merged" | "stopped" => &[
            ("time", "time"),
            ("repo", "repo"),
            ("pr", "count"),
            ("event", "text"),
            ("head", "commit or empty"),
            ("signed_head", "commit or empty"),
            ("detail", "text"),
            ("approval", "sign or null"),
        ],
        _ => return None,
    };
    Some(fields)
}

/// `YYYY-MM-DDTHH:MM:SSZ`, as [`utc`] writes it.
fn is_utc(t: &str) -> bool {
    t.len() == 20
        && t.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            19 => b == b'Z',
            _ => b.is_ascii_digit(),
        })
}

/// `owner/name`, each of plain characters.
fn is_repo(r: &str) -> bool {
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    r.split_once('/')
        .is_some_and(|(owner, name)| plain(owner) && plain(name))
}

/// An approval id as `--approval` takes it ([`approval_id`]), exactly.
fn is_approval(a: &str) -> bool {
    approval_id(a).is_ok_and(|id| id == a)
}

/// Whether `f` has `form`, the one way cake writes a field ([`fields_of`]).
pub fn fits(form: &str, f: &Value) -> bool {
    let commit = |f: &Value| f.as_str().is_some_and(recorded_commit);
    match form {
        "time" => f.as_str().is_some_and(is_utc),
        "repo" => f.as_str().is_some_and(is_repo),
        "number" => f.as_u64().is_some_and(|n| n >= 1),
        "count" => f.is_u64(),
        "text" => f.is_string(),
        "words" => f.as_str().is_some_and(|t| !t.is_empty()),
        "yes/no" => f.is_boolean(),
        "commit" => commit(f),
        "commit or null" => f.is_null() || commit(f),
        "commit or empty" => f == "" || commit(f),
        "approval or null" => f.is_null() || f.as_str().is_some_and(is_approval),
        "number or null" => f.is_null() || fits("number", f),
        "words or null" => f.is_null() || fits("words", f),
        "list of words" => f
            .as_array()
            .is_some_and(|l| l.iter().all(|e| fits("words", e))),
        // the verified sign a run carries out: its id, and who signed it if that is known
        "sign or null" => {
            f.is_null()
                || f.as_object().is_some_and(|a| {
                    a.len() == 2
                        && a.get("id").is_some_and(|i| fits("words", i))
                        && a.get("signer").is_some_and(|s| fits("words or null", s))
                })
        }
        "outcome" => f.as_str().is_some_and(|o| OUTCOMES.contains(&o)),
        "infrastructure end" => f
            .as_str()
            .is_some_and(|w| w == TIMEOUT_CANCELLED || w == KILLED_BY_RUNNER),
        "terms" => f.as_object().is_some_and(|t| {
            t.len() == 7
                && t.get("repo").is_some_and(|r| fits("repo", r))
                && t.get("prs")
                    .and_then(Value::as_array)
                    .is_some_and(|p| !p.is_empty() && p.iter().all(|e| fits("words", e)))
                && t.get("trunk").is_some_and(|r| fits("words", r))
                && t.get("signer").is_some_and(|r| fits("words", r))
                && t.get("approved")
                    .is_some_and(|a| fits("approval or null", a))
                && t.get("lander_sha256")
                    .is_some_and(|h| fits("words or null", h))
                && t.get("required").is_some_and(|r| fits("list of words", r))
        }),
        _ => false,
    }
}

/// Every line of a `land.jsonl` is a record cake wrote, exactly as it writes it, or the line is
/// refused: `land.jsonl` is local state, so a record that is not whole and canonical is not read
/// at all. A line is a JSON object with an event cake writes and exactly that event's fields
/// ([`fields_of`]), each of its one form ([`fits`]); it is, byte for byte, the line cake writes for
/// them ([`canonical`]), so spacing, padding, another key order, a repeated field or an escape
/// cake does not write refuses it. An attempt's `order` is derived from its own `repo`, `pr`,
/// `root` and `approved` ([`order_id`]) and must be that, so no line can leave its order by an
/// edit of the order alone. A verdict's `final` is read from its outcome ([`is_final`]) and must
/// say the same; its words name its own repo and approval. An empty line holds no record and is
/// let through. `Err` names the first line refused, by number (from 1): the readers skip nothing,
/// so the land is refused (it fails closed).
///
/// What a file alone cannot show: whole lines removed, or the file itself. A rerun after that
/// rests on the sign gate (#432), not on this record.
pub fn audit_lines(audit: &str) -> std::result::Result<(), String> {
    for (i, l) in audit.split('\n').enumerate() {
        let at = i + 1;
        if l.is_empty() {
            continue;
        }
        let v: Value =
            serde_json::from_str(l).map_err(|e| format!("line {at} is not a JSON line ({e})"))?;
        let Some(record) = v.as_object() else {
            return Err(format!("line {at} is not a record (a JSON object)"));
        };
        let Some(event) = record.get("event").and_then(Value::as_str) else {
            return Err(format!("line {at} names no event"));
        };
        let Some(fields) = fields_of(event) else {
            return Err(format!(
                "line {at} has an event this reader does not know, `{event}`"
            ));
        };
        if let Some(k) = record.keys().find(|k| !fields.iter().any(|(f, _)| f == k)) {
            return Err(format!(
                "line {at} (`{event}`) has a field cake does not write, `{k}`"
            ));
        }
        for (field, form) in fields {
            let Some(f) = record.get(*field) else {
                return Err(format!("line {at} (`{event}`) has no `{field}`"));
            };
            if !fits(form, f) {
                let what = match *form {
                    "commit" => "a commit id (40 lowercase hex digits)".to_string(),
                    "commit or null" => {
                        "a commit id (40 lowercase hex digits) nor null".to_string()
                    }
                    "commit or empty" => {
                        "a commit id (40 lowercase hex digits) nor empty".to_string()
                    }
                    other => format!("of its form ({other})"),
                };
                return Err(format!(
                    "line {at} (`{event}`) has a `{field}` that is not {what}: {f}"
                ));
            }
        }
        if event.starts_with("attempt") {
            let derived = order_id(
                record["repo"].as_str().unwrap_or_default(),
                record["pr"].as_u64().unwrap_or_default(),
                record["root"].as_str().unwrap_or_default(),
                record["approved"].as_str(),
            );
            if record["order"] != derived.as_str() {
                return Err(format!(
                    "line {at} (`{event}`) names the order {}, and its own repo, pr, root and approval make {derived:?}: an order is derived, never read alone",
                    record["order"]
                ));
            }
        }
        if event == "attempt" {
            if record["terms"]["repo"] != record["repo"]
                || record["terms"]["approved"] != record["approved"]
            {
                return Err(format!(
                    "line {at} (`{event}`) records words of another repo or approval than its own"
                ));
            }
            // whether it is final is read from its outcome; a record that says otherwise is refused
            let outcome = record["outcome"].as_str().unwrap_or_default();
            if record["final"] != is_final(outcome) {
                return Err(format!(
                    "line {at} (`{event}`) records `final` {} with the outcome `{outcome}`, which is {}",
                    record["final"],
                    if is_final(outcome) {
                        "final"
                    } else {
                        "not final"
                    }
                ));
            }
        }
        if canonical(&v).to_string() != l {
            return Err(format!(
                "line {at} (`{event}`) is not written as cake writes it: spacing, padding, another key order, a repeated field or an escape cake does not write"
            ));
        }
    }
    Ok(())
}

impl Land {
    /// The order of pull request `n` pinned at `queued`: named by the head its chain of signatures
    /// starts at, and by the approval this run carries out.
    fn order_of(&self, n: u64, queued: &str) -> String {
        order_id(
            &self.hub.repo,
            n,
            &root_of(&self.records, n, queued),
            self.approved.as_deref(),
        )
    }

    /// `land.jsonl`, the record of every order's attempts: empty when it does not exist yet. One
    /// that cannot be read is an error naming it: nothing is decided on a record that is not
    /// known, so the landing is refused (it fails closed).
    fn failed_verdict(&self, order: &str) -> PathBuf {
        self.state
            .join(format!("failed-verdict-{}", cake_core::pins::sha256(order)))
    }

    fn audit_text(&self) -> Result<String> {
        let file = self.state.join("land.jsonl");
        match std::fs::read_to_string(&file) {
            Ok(text) => match audit_lines(&text) {
                Ok(()) if text.is_empty() || text.ends_with('\n') => Ok(text),
                Ok(()) => bail!(
                    "{}: line {} is incomplete",
                    file.display(),
                    text.lines().count()
                ),
                Err(why) => bail!(
                    "{}: {why}: a record that cannot be read whole is not known, so this order is refused: this needs a new sign; nothing was done",
                    file.display()
                ),
            },
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && file
                        .symlink_metadata()
                        .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(String::new())
            }
            Err(e) => bail!(
                "{} could not be read ({e}): what came of this order's attempts is not known, so it is refused; nothing was done",
                file.display()
            ),
        }
    }

    /// Write the beginning before any signature, including signing ahead in the survey.
    fn begin(&mut self, o: &mut Outcome, tip: &str) -> std::result::Result<(), Stop> {
        let Some(head) = &o.queued_head else { return Ok(()) };
        let order = self.order_of(o.number, head);
        if self.begun.contains_key(&order) {
            return Ok(());
        }
        let file = self.state.join("land.jsonl");
        let audit = self.audit_text().map_err(|e| stopped(format!("{e:#}")))?;
        // nothing is begun on a history that contradicts itself, nor after a final verdict
        let held = self.history_of(&audit, &order)?;
        if let Some(last) = spent_by(&audit, &order) {
            return Err(spent(format!(
                "its order {order} was spent by attempt {last}, which was final: it takes a new approval (--approval with its id); nothing was done"
            )));
        }
        let open = unended(&audit, &order).and_then(|v| v["attempt"].as_u64());
        if let Some(open) = open
            && Some(open) != o.resumes
        {
            return Err(stopped(format!(
                "attempt {open} at its order {order} wrote no verdict; this needs a new sign"
            )));
        }
        let number = audit
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["order"] == order)
            .filter_map(|v| v["attempt"].as_u64())
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| stopped(format!("{}: attempt number overflow", file.display())))?;
        // a later attempt carries the order's words, and the trunk commit its first signed
        // attempt stands on, forward unchanged ([`order_history`])
        let terms = held
            .as_ref()
            .and_then(|h| h.get("terms"))
            .unwrap_or(&self.terms)
            .clone();
        let onto = held
            .as_ref()
            .filter(|h| h["signed_head"] != "")
            .and_then(|h| h["onto"].as_str())
            .unwrap_or(tip)
            .to_string();
        o.onto = onto.clone();
        let line = json!({
            "time": utc(now()),
            "repo": self.hub.repo,
            "pr": o.number,
            "approval": self.audit_approval(),
            "event": "attempt-begun",
            "order": order,
            "root": root_of(&self.records, o.number, head),
            "approved": self.approved,
            "attempt": number,
            "resumes": o.resumes,
            "head": o.head,
            "signed_head": o.signed_head,
            "onto": Some(onto).filter(|t| !t.is_empty()),
            "terms": terms,
        });
        write_record(&file, &line).map_err(|e| {
            stopped(format!(
                "the start of attempt {number} at its order {order} could not be written to {} ({e:#}): without it a verdict could be lost, so it is refused; nothing was done",
                file.display()
            ))
        })?;
        self.rec.land_attempt(o.number, &order, number, o.resumes);
        if let Some(held) = held {
            self.held.insert(order.clone(), held);
        }
        self.begun.insert(order, number);
        Ok(())
    }

    /// [`order_history`] of `order`, its contradiction a stop that names the file and the line.
    /// A record that is not whole is refused before this, by [`audit_lines`].
    fn history_of(&self, audit: &str, order: &str) -> std::result::Result<Option<Value>, Stop> {
        order_history(audit, order).map_err(|why| {
            stopped(format!(
                "{}: {why}: the record of its order {order} contradicts itself, so it is refused (it fails closed): this needs a new sign; nothing was done",
                self.state.join("land.jsonl").display()
            ))
        })
    }

    /// The did-record of one attempt at an order, in `land.jsonl`: an Activity (this run, an
    /// instance of `cake land`) that used the order, numbered among the attempts at it, with what
    /// came of it and whether that is final. A final attempt spends the order: it landed, a check
    /// failed on the change, the head moved, or a stop a person must read. A parked one leaves it
    /// standing. Only an attempt this run began ([`Land::begin`]) gets a line. A line that cannot
    /// be written is an error: the run fails, and its begun line makes the next run refuse.
    fn attempt(&self, o: &Outcome, fin: bool) -> Result<()> {
        self.attempt_as(o, &o.state, fin)
    }

    /// [`Land::attempt`], recorded with `outcome` in place of the line's state ([`SPENT`] for a
    /// final stop). With the signed commit it records `onto`, the trunk commit that commit stands
    /// on (its one parent; null when that cannot be read, as is a signed commit there is none of): a
    /// parked attempt resumes only while the trunk is still there.
    fn attempt_as(&self, o: &Outcome, outcome: &str, fin: bool) -> Result<()> {
        let Some(head) = &o.queued_head else { return Ok(()) };
        let order = self.order_of(o.number, head);
        let Some(&number) = self.begun.get(&order) else { return Ok(()) };
        let file = self.state.join("land.jsonl");
        let signed = o.signed_head.clone().unwrap_or_default();
        // a resumed attempt carries the order's words and the trunk commit its first signed
        // attempt stands on forward unchanged: a later verdict never loosens them
        let held = self.held.get(&order);
        let terms = held
            .and_then(|h| h.get("terms"))
            .unwrap_or(&self.terms)
            .clone();
        let onto = match held.filter(|h| h["signed_head"] != "") {
            Some(h) => h["onto"].as_str().unwrap_or("").to_string(),
            None if signed.is_empty() => o.onto.clone(),
            None => match self.git.parents(&signed) {
                Ok(p) if p.len() == 1 => p[0].clone(),
                _ => String::new(),
            },
        };
        let onto = Some(onto).filter(|t| !t.is_empty());
        // a final stop is recorded as spent: whether a verdict is final is read from its outcome
        let outcome = if fin && outcome != LANDED {
            SPENT
        } else {
            outcome
        };
        let line = json!({
            "time": utc(now()),
            "repo": self.hub.repo,
            "pr": o.number,
            "event": "attempt",
            "approval": self.audit_approval(),
            "order": order,
            "root": root_of(&self.records, o.number, head),
            "approved": self.approved,
            "attempt": number,
            "outcome": outcome,
            "resumes": o.resumes,
            "check_waits": o.check_waits,
            "final": fin,
            "head": Some(&o.head).filter(|h| !h.is_empty()),
            "signed_head": o.signed_head,
            "onto": onto,
            "detail": o.detail,
            "terms": terms,
        });
        if let Err(e) = write_record(&file, &line) {
            let failure = self.failed_verdict(&order);
            write_record(&failure, &line).with_context(|| {
                format!(
                    "verdict was not written to {} ({e:#}); could not record that failure in {}",
                    file.display(),
                    failure.display()
                )
            })?;
            return Err(e).with_context(|| format!(
                "{}: the verdict of attempt {number} at its order {order} was not written to {}",
                o.number, file.display()
            ));
        }
        Ok(())
    }

    fn audit_approval(&self) -> Value {
        self.under.as_ref().map_or(Value::Null, |id| {
            json!({
                "id": id, "signer": self.approval_signer,
            })
        })
    }

    fn audit(&self, pr: u64, event: &str, head: &str, signed: &str, detail: &str) -> Result<()> {
        write_record(
            &self.state.join("land.jsonl"),
            &json!({
                "time": utc(now()),
                "repo": self.hub.repo,
                "pr": pr,
                "event": event,
                "head": head,
                "signed_head": signed,
                "detail": detail,
                "approval": self.audit_approval(),
            }),
        )
    }

    /// [`Land::audit`] for an event that already happened: a line that cannot be written is said,
    /// and changes nothing.
    fn audit_after(&self, pr: u64, event: &str, head: &str, signed: &str, detail: &str) {
        if let Err(e) = self
            .audit_text()
            .and_then(|_| self.audit(pr, event, head, signed, detail))
        {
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
    /// A pull request merged into any other branch has not landed, and stops. An open one must
    /// be landable, and at the head the queue names for it when the queue names one (that head,
    /// or a commit this state directory signed in its place). `tip`: the trunk as this run last
    /// fetched it, which a parked attempt must still be on to resume ([`resumes`]).
    fn admit(&self, o: &mut Outcome, view: &View, tip: &str) -> std::result::Result<bool, Stop> {
        if view.merged {
            if view.base != self.trunk {
                return Err(spent(format!(
                    "it was merged into {}, not into {}",
                    view.base, self.trunk
                )));
            }
            return Ok(true);
        }
        self.approved_branch(o, view)?;
        self.landable(view)?;
        if let Some(queued) = &o.queued_head
            && !is_queued_head(&self.records, o.number, &view.head, queued)
        {
            return Err(spent(format!(
                "the head moved since it was queued: it is {} now, and the queue names {}",
                short(&view.head),
                short(queued)
            )));
        }
        if let Some(queued) = &o.queued_head {
            let order = self.order_of(o.number, queued);
            let failure = self.failed_verdict(&order);
            match failure.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => {
                    return Err(stopped(format!(
                        "a verdict was not recorded in land.jsonl ({}); this needs a new sign",
                        failure.display()
                    )));
                }
            }
            let audit = self.audit_text().map_err(|e| stopped(format!("{e:#}")))?;
            let held = self.history_of(&audit, &order)?;
            if self.begun.contains_key(&order) {
                return Ok(false);
            }
            if let Some(last) = spent_by(&audit, &order) {
                return Err(spent(format!(
                    "its order {order} was spent by attempt {last}, which was final: it takes a new approval (--approval with its id); nothing was done"
                )));
            }
            if let Some(mut prior) = unended(&audit, &order) {
                let number = prior["attempt"].clone();
                if audit
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .any(|v| {
                        v["event"] == "attempt-merging"
                            && v["order"] == order
                            && v["attempt"] == number
                    })
                {
                    return Err(stopped(format!(
                        "attempt {number} at its order {order} reached the merge and wrote no verdict; this needs a new sign"
                    )));
                }
                if let Some(signed) = audit
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .filter(|v| {
                        v["event"] == "attempt-signed"
                            && v["order"] == order
                            && v["attempt"] == number
                    })
                    .last()
                {
                    prior["signed_head"] = signed["signed_head"].clone();
                }
                // A crash before a push can leave the pin on the branch. A crash after
                // a push must name that attempt's exact signed commit in the journal. An
                // earlier attempt that signed holds the order to its commit and trunk, whatever
                // this one did ([`order_history`]).
                match held.as_ref().filter(|h| h["signed_head"] != "") {
                    Some(h) => {
                        prior["signed_head"] = h["signed_head"].clone();
                        prior["onto"] = h["onto"].clone();
                    }
                    None if Some(view.head.as_str()) == o.queued_head.as_deref() => {
                        prior["signed_head"] = json!("");
                    }
                    None => {}
                }
                prior["outcome"] = json!(PARKED);
                let why = self.check_resume(&prior, &view.head, tip).err();
                if let Some(why) = why {
                    return Err(stopped(format!(
                        "attempt {number} at its order {order} wrote no verdict: {why}; this needs a new sign"
                    )));
                }
                o.resumes = number.as_u64();
            } else if let Some(mut prior) =
                held.as_ref().filter(|h| h["signed_head"] != "").cloned()
            {
                // the first attempt that signed holds the order, whatever its last verdict says:
                // the same words, its signed commit, on the trunk commit that commit stands on
                prior["outcome"] = json!(PARKED);
                self.check_resume(&prior, &view.head, tip).map_err(|why| stopped(format!(
                    "attempt {} at its order {order} parked, and this run does not resume it as it parked: {why}; nothing was done",
                    prior["attempt"]
                )))?;
                o.resumes = prior["last"].as_u64();
            } else if let Some(mut prior) = last_attempt(&audit, &order) {
                // An unsigned parked verdict leaves the attempt it parked to resume.
                prior["outcome"] = json!(PARKED);
                self.check_resume(&prior, &view.head, tip).map_err(|why| stopped(format!(
                    "attempt {} at its order {order} parked, and this run does not resume it as it parked: {why}; nothing was done",
                    prior["attempt"]
                )))?;
                o.resumes = prior["attempt"].as_u64();
            } else if let Some(prior) = &held
                && let Err(why) = same_words(prior, &self.terms)
            {
                // any other verdict that did not spend the order holds the next run to every word
                // it was begun with, as a resume is held ([`Land::check_resume`])
                return Err(stopped(format!(
                    "attempt {} at its order {order} {} with no signed commit, and this run is not under the words it was begun with: {why}; this needs a new sign; nothing was done",
                    prior["last"],
                    prior["last_outcome"].as_str().unwrap_or("ended")
                )));
            } else if Some(view.head.as_str()) != o.queued_head.as_deref()
                && audit
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .any(|v| {
                        let Some(previous_order) = v["order"].as_str() else {
                            return false;
                        };
                        previous_order != order
                            && v["pr"].as_u64() == Some(o.number)
                            && v["signed_head"] == view.head
                            && spent_by(&audit, previous_order).is_none()
                            && (v["outcome"] == PARKED
                                || (v["event"] == "attempt-signed"
                                    && unended(&audit, previous_order)
                                        .is_some_and(|begun| begun["attempt"] == v["attempt"])))
                    })
            {
                return Err(stopped(
                    "a resume requires the same --approval; a fresh sign must pin the current head",
                ));
            }
        }
        Ok(false)
    }

    fn check_resume(
        &self,
        prior: &Value,
        head: &str,
        tip: &str,
    ) -> std::result::Result<(), String> {
        resumes(prior, &self.terms, head, tip)?;
        if prior["onto"].as_str().filter(|o| !o.is_empty()) != Some(tip) {
            return Err("trunk moved or was not recorded; this needs a new sign".to_string());
        }
        if prior["signed_head"].as_str().is_none_or(str::is_empty) && prior["head"] != head {
            return Err("the branch no longer holds the recorded head".to_string());
        }
        if self.under.is_none() || prior["terms"]["approved"] != self.terms["approved"] {
            return Err("the resume needs the same --approval".to_string());
        }
        if self.terms["lander_sha256"].as_str().is_none()
            || prior["terms"]["lander_sha256"] != self.terms["lander_sha256"]
        {
            return Err("the resume needs the same --lander-sha256".to_string());
        }
        if prior["terms"]["required"] != self.terms["required"] {
            return Err("the required checks changed; this needs a new sign".to_string());
        }
        Ok(())
    }

    fn approved_branch(&self, o: &Outcome, view: &View) -> std::result::Result<(), Stop> {
        // with no `--approval` there is no sign and nothing pinned to compare
        if self.under.is_none() {
            return Ok(());
        }
        // under `--approval` the gate always reads a pins record; none here is refused, never
        // read as "nothing pinned"
        let Some(pins) = &self.approval_pins else {
            return Err(stopped(format!(
                "approval {}: no pins record to check {}#{} against",
                self.under.as_deref().unwrap_or_default(),
                self.hub.repo,
                o.number
            )));
        };
        if !pins.iter().any(|p| {
            p.repo == sign_lock::repo_key(&self.hub.repo)
                && p.pr == Some(o.number)
                && Some(p.head.as_str()) == o.queued_head.as_deref()
                && p.branch
                    .as_deref()
                    .is_none_or(|b| b == sign_lock::branch_key(&view.branch))
        }) {
            return Err(stopped(format!(
                "approval {}: pins record does not cover {}#{} on branch {}",
                self.under.as_deref().unwrap_or_default(),
                self.hub.repo,
                o.number,
                view.branch
            )));
        }
        Ok(())
    }

    /// Has pull request `m` landed on the trunk as `onto` has it? Merged is not enough: its base
    /// must be the trunk, and the commit it became must be in `onto`'s history.
    fn landed_on_trunk(&self, m: u64, onto: &str) -> Result<bool> {
        let v = self.hub.view(m)?;
        let became = if trunk::is_commit_id(&v.merge_commit) {
            v.merge_commit.clone()
        } else {
            self.merged_as.get(&m).cloned().unwrap_or_default()
        };
        Ok(v.merged
            && v.base == self.trunk
            && trunk::is_commit_id(&became)
            && self.git.has(&became)
            && self.git.is_ancestor(&became, onto)?)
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

    /// The proof that a head the heads record names as signed is what this landing makes of the head
    /// it replaced, and so of the head the queue pinned: the record says only which head to
    /// replay. For each recorded link (original O, signed S), back to a head no record names as
    /// signed: S has exactly one parent P, P is on the trunk (`onto` contains it), and the tree
    /// [`Land::build`] makes of O on P, the same step that made S, is S's tree. Message and author
    /// are not part of the claim; tree and parent are. Anything else stops, final, and nothing is
    /// resumed or signed. The head the replay ends at is what the queue's pin is checked against
    /// ([`is_queued_head`], in `admit`).
    /// Evidence that cannot be read (a fetch, a git read, GitHub's word on a parent pull request
    /// that fails) proves nothing either way: it parks, not final, and the same command tries
    /// again. Only evidence read and found not to hold spends the order.
    fn proven(&self, n: u64, head: &str, onto: &str) -> std::result::Result<(), Stop> {
        match self.derived(n, head, onto) {
            Ok(_) => Ok(()),
            Err(Unproven::Mismatch(why)) => Err(spent(why)),
            Err(Unproven::Unavailable(why)) => Err(parked(format!(
                "the proof that {} is derived from the pinned head could not be read ({why}): nothing is known against it, nothing was signed, and the order stands; the same command tries again",
                short(head)
            ))),
        }
    }

    fn derived(&self, n: u64, head: &str, onto: &str) -> std::result::Result<String, Unproven> {
        let mismatch = |why: String| -> std::result::Result<String, Unproven> {
            Err(Unproven::Mismatch(why))
        };
        let mut at = head.to_string();
        for _ in 0..=self.records.len() {
            let Some(r) = self.records.iter().find(|r| r.pr == n && r.signed == at) else {
                return Ok(at);
            };
            let parents = self.git.parents(&at).map_err(unavailable)?;
            let [p] = parents.as_slice() else {
                return mismatch(format!(
                    "{} is recorded as signed for {}, but it has {} parents, not one: it is not resumed, and nothing is signed",
                    short(&at),
                    short(&r.original),
                    parents.len()
                ));
            };
            if !self.git.is_ancestor(p, onto).map_err(unavailable)? {
                return mismatch(format!(
                    "{} is recorded as signed for {}, but its parent {} is not on {}: it is not resumed, and nothing is signed",
                    short(&at),
                    short(&r.original),
                    short(p),
                    self.trunk
                ));
            }
            if !self.git.has(&r.original) {
                self.git.fetch_commit(&r.original).map_err(unavailable)?;
            }
            let replaying = format!("replaying {} on {}", short(&r.original), short(p));
            let made = match self.build(n, &r.original, p, &|m: u64| self.landed_on_trunk(m, p)) {
                Ok(made) => made,
                Err(s) if s.unread => {
                    return Err(Unproven::Unavailable(format!("{replaying}: {}", s.detail)));
                }
                Err(s) => return mismatch(format!("{replaying}: {}", s.detail)),
            };
            if made.tree != self.git.tree_of(&at).map_err(unavailable)? {
                return mismatch(format!(
                    "{} is recorded as signed for {}, but its tree is not what this landing makes of {} on {}: it is not resumed, and nothing is signed",
                    short(&at),
                    short(&r.original),
                    short(&r.original),
                    short(p)
                ));
            }
            at = r.original.clone();
        }
        mismatch(format!(
            "the heads record for {n} goes round in a loop: it is not resumed, and nothing is signed"
        ))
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
        let merge_base = self.git.raw(&["merge-base", onto, head])?;
        let mut base = match merge_base.status.code() {
            Some(0) => String::from_utf8_lossy(&merge_base.stdout)
                .trim()
                .to_string(),
            Some(1) => return Err(stopped(format!("it shares no history with {trunk}"))),
            _ => {
                return Err(
                    anyhow::anyhow!("git merge-base: {}", command_detail(&merge_base)).into(),
                );
            }
        };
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
                if !self.git.has(h) {
                    self.git.fetch_commit(h)?;
                }
                Ok(self.git.is_ancestor(h, head)? && !self.git.is_ancestor(h, onto)?)
            },
            &mut |h: &str| {
                self.git
                    .ok(&["rev-list", "--count", h])?
                    .parse()
                    .context("read commit count")
            },
        )?;
        let mut stacked_on = None;
        if let Some((m, original)) = stacked {
            if !landed(m)? {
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
                    fin: true,
                    unread: false,
                });
            }
        };
        if tree == self.git.tree_of(onto)? {
            return Err(stopped(format!(
                "it has no change left against {trunk} (was it landed another way?)"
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
        o: &Outcome,
        view: &View,
        head: &str,
        onto: &str,
        built: &Built,
    ) -> std::result::Result<String, Stop> {
        let n = o.number;
        // a branch the guard would refuse costs no signature
        trunk::refuse("cake land", &view.branch, &self.trunks)
            .map_err(|e| acting(format!("{e:#}")))?;
        // nor a branch a live sign pins: it moves only under that sign (`--approval`), from
        // exactly the head the sign pins (cake_core::sign_lock)
        cake_core::sign_lock::refuse(
            "cake land",
            &self.hub.repo,
            &view.branch,
            head,
            self.under.as_deref(),
        )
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
                self.git.sign(&built.tree, onto, &file)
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
            .and_then(|()| {
                let Some(pin) = &o.queued_head else {
                    return Ok(());
                };
                let order = self.order_of(n, pin);
                write_record(
                    &self.state.join("land.jsonl"),
                    &json!({
                        "time": utc(now()),
                        "repo": self.hub.repo,
                        "pr": n,
                        "event": "attempt-signed",
                        "order": order,
                        "root": root_of(&self.records, n, pin),
                        "approved": self.approved,
                        "approval": self.audit_approval(),
                        "attempt": self.begun[&order],
                        "signed_head": signed,
                    }),
                )
            })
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
        // the fleet pre-push hook reads the same pins: it lets this push through only as the sign's
        // own (CAKE_UNDER_SIGN), from the head the sign pins
        let mut push = self.git.cmd();
        push.args(&argv).stdin(Stdio::null());
        if let Some(sign) = &self.under {
            push.env(cake_core::sign_lock::UNDER_ENV, sign);
        }
        let o = push
            .output()
            .with_context(|| format!("run git {}", argv.join(" ")))
            .map_err(|e| acting(format!("{e:#}")))?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            // why it was refused is read from the remote, not from git's words: the lease was on
            // `head`, so a branch that is anywhere else by now (or gone) has moved
            let moved = self.git.branch_moved(&self.hub.base, &view.branch, head);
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
    /// fetched, and held to the built tree, its one parent and GitHub's word that it is verified,
    /// all before the scratch branch is deleted again, whatever happened. The commit.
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
        if self.git.tree_of(&oid)? != tree {
            bail!(
                "the commit GitHub made, {}, does not hold the tree that was built",
                short(&oid)
            );
        }
        if self.git.parents(&oid)? != [parent.to_string()] {
            bail!(
                "the commit GitHub made, {}, does not stand on {} alone",
                short(&oid),
                short(parent)
            );
        }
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
    fn wait_for_checks(&self, o: &mut Outcome, sha: &str) -> std::result::Result<(), Stop> {
        let n = o.number;
        let branch = &o.branch;
        let waits = &mut o.check_waits;
        let mut note_wait = |method| {
            if !waits.contains(&method) {
                waits.push(method);
            }
            self.rec.land_wait(n, method);
        };
        self.rec.at(n, runs::WAITING_CHECKS);
        eprintln!("{n}: waiting for the checks of {}", short(sha));
        let path = format!("/repos/{}/commits/{sha}/check-runs", self.hub.repo);
        // the CI doorbell, subscribed before the first read (doorbell.rs); without it, every 20 s
        let mut bell = match crate::doorbell::path()
            .ok_or_else(|| "none named".to_string())
            .and_then(|p| crate::doorbell::Doorbell::subscribe(&p, &self.hub.repo, sha))
        {
            Ok(b) => {
                eprintln!("{n}: reading the checks on each CI event for {} (hooks-edge's doorbell)", short(sha));
                note_wait("CI doorbell");
                Some(b)
            }
            Err(e) => {
                eprintln!("{n}: no CI doorbell ({e}); reading the checks every {SETTLE_SECS} s");
                note_wait("reads every 20 s");
                None
            }
        };
        // a cancelled or failed run's annotations, read once per run: did the infrastructure end
        // it (its job's timeout, the runner's kill)? Each such run is recorded against this head,
        // and past INFRA_RERUNS the next one is final.
        let mut ended: BTreeMap<i64, Option<&'static str>> = BTreeMap::new();
        let audit = self.state.join("land.jsonl");
        let done = wait_checks_noting(
            &mut || {
                let v = cake_gh::land::check_runs(&mut |p: &str| self.hub.get(p), &path)
                    .map_err(|e| format!("{e:#}"))?;
                let mut runs = newest_runs(&v).map_err(|e| format!("{e:#}"))?;
                for (id, name, conclusion) in ended_with_annotations(&v) {
                    // an answer is kept. A read that fails is a reading that failed: it goes
                    // through the count of failed readings (three in a row park the land), and
                    // the run is not judged on its own conclusion until its annotations are read
                    let end = match ended.get(&id) {
                        Some(e) => *e,
                        None => {
                            let a = self
                                .hub
                                .get(&format!("/repos/{}/check-runs/{id}/annotations", self.hub.repo))
                                .map_err(|e| {
                                    format!("the annotations of run {id} ({name}) could not be read: {e:#}")
                                })?;
                            *ended.entry(id).or_insert(infra_end(&conclusion, &a))
                        }
                    };
                    let Some(end) = end else { continue };
                    let seen = infra_runs_of(&self.audit_text().map_err(|e| format!("{e:#}"))?, sha);
                    // a run already recorded keeps the verdict recorded with it, whatever order
                    // its id has among the others
                    let mark = if let Some(&over) = seen.get(&id) {
                        if over { INFRA_TOO_OFTEN } else { end }
                    } else {
                        // every run the infrastructure ended is recorded with its verdict (`over`:
                        // past the bound), the one past the bound too; a record that cannot be
                        // written cannot bound the re-runs: final
                        let over = seen.len() >= INFRA_RERUNS;
                        let line = json!({
                            "time": utc(now()),
                            "repo": self.hub.repo,
                            "pr": n,
                            "event": "infra-ended",
                            "head": sha,
                            "check": name,
                            "run": id,
                            "why": end,
                            "over": over,
                        });
                        match write_record(&audit, &line) {
                            Err(e) => {
                                eprintln!("{n}: the infra-ended line was not written ({e:#}): final");
                                INFRA_TOO_OFTEN
                            }
                            Ok(()) if over => INFRA_TOO_OFTEN,
                            Ok(()) => end,
                        }
                    };
                    for r in runs.iter_mut().filter(|r| r.name == name) {
                        r.conclusion = mark.to_string();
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
                    note_wait("reads every 20 s");
                }
                let s = secs.min(SETTLE_SECS);
                self.sleeper.sleep(s);
                s
            },
            &mut |line: String| {
                eprintln!("{n}: {line}");
                self.rec.touch();
            },
            self.check_ceiling,
            &mut || {
                let view = self.hub.view(n).map_err(|e| NotPassed {
                    why: format!("could not read the pull request head ({e:#})"),
                    fin: false,
                })?;
                if view.head == sha {
                    return Ok(());
                }
                let actual =
                    self.git
                        .branch_head(&self.hub.base, branch)
                        .map_err(|e| NotPassed {
                            why: format!("could not read the branch head ({e:#})"),
                            fin: false,
                        })?;
                if actual.as_deref() == Some(sha) {
                    return Ok(());
                }
                Err(NotPassed {
                    why: format!(
                        "the head moved: expected {sha}, found {}",
                        actual.as_deref().unwrap_or("no branch")
                    ),
                    fin: true,
                })
            },
        );
        match done {
            Ok(summary) => {
                eprintln!("{n}: {summary}");
                Ok(())
            }
            Err(NotPassed { why, fin: true }) => Err(spent(format!(
                "{why}. It is not merged; the signed commit stays on its branch"
            ))),
            Err(NotPassed { why, fin: false }) => Err(parked(format!(
                "{why}. No verdict on the change: it is not merged, the signed commit {} stays on its branch, and the order stands; the same command resumes at the wait for checks",
                short(sha)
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

    /// Wait until GitHub itself says the pull request can merge at `sha`, bounded by the ceiling.
    fn wait_mergeable(&self, n: u64, sha: &str) -> std::result::Result<(), Stop> {
        self.rec.at(n, runs::WAITING_MERGE);
        let mut elapsed = 0;
        loop {
            let last = match self.hub.view(n) {
                Ok(v) if v.head != sha && self.git.branch_moved(&self.hub.base, &v.branch, sha) => {
                    return Err(spent(format!(
                        "the head moved: expected {sha}, found {}",
                        v.head
                    )));
                }
                Ok(v) => match mergeable(&v.merge_state, v.head == sha) {
                    Mergeable::Yes => return Ok(()),
                    Mergeable::Conflict => {
                        return Err(Stop {
                            state: CONFLICT,
                            detail: format!("GitHub says it conflicts with {}", self.trunk),
                            acting: false,
                            fin: true,
                            unread: false,
                        });
                    }
                    Mergeable::NotYet(why) => why,
                },
                Err(e) => format!("it could not be read ({e:#})"),
            };
            // a line a minute at least (each pass is 20 seconds), and at once for a failed read
            if elapsed % 60 == 0 || last.starts_with("it could not be read") {
                eprintln!(
                    "{n}: waiting for GitHub to say it can merge, {} min elapsed ({last})",
                    elapsed / 60
                );
            }
            self.rec.touch();
            if elapsed >= self.check_ceiling {
                return Err(parked(format!(
                    "{last} after {elapsed} seconds. It is not merged; the signed commit stays on its branch"
                )));
            }
            let delay = SETTLE_SECS.min(self.check_ceiling - elapsed);
            self.sleeper.sleep(delay);
            elapsed += delay;
        }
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
        if self.admit(o, &view, today)? {
            o.state = ALREADY_LANDED.to_string();
            return Ok(());
        }
        self.git.fetch_commit(&view.head)?;
        // step 3, on the simulated trunk
        self.proven(n, &view.head, sim)?;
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
        let on = sim.clone();
        let built = self.build(n, &view.head, &on, &|m: u64| -> Result<bool> {
            Ok(pretend.contains(&m) || self.landed_on_trunk(m, &on)?)
        })?;
        o.stacked_on = built.stacked_on;
        // a base that is not the trunk must be the branch of the pull request it stands on
        self.base_is_sound(&view, &built)?;
        let mut parent_waits = None;
        if let Some(m) = built.stacked_on
            && !self.landed_on_trunk(m, today)?
        {
            parent_waits = Some(m);
        }
        // Can it be signed ahead? Only when the commit signed on today's trunk still merges
        // after the ones before it have landed.
        let mut next_tree = built.tree.clone();
        let mut signed: Option<String> = None;
        let later: Option<String> = if o.resumes.is_some() {
            Some("resuming when reached".to_string())
        } else if !ahead {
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
                    self.landed_on_trunk(m, today)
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
                                self.begin(o, today)?;
                                let s = self.sign_and_push(o, &view, &view.head, today, &alone)?;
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
        verify_live: &dyn Fn() -> Result<VerifiedApproval>,
    ) -> std::result::Result<(), Stop> {
        let n = o.number;
        if matches!(o.state.as_str(), STOPPED | CONFLICT | NOT_REACHED) {
            o.detail.clear();
        }
        self.rec.at(n, runs::READING);
        let view = self.hub.view(n).map_err(evidence)?;
        if o.head.is_empty() {
            o.fill(&view);
        }
        // the trunk is read before the pull request is admitted: a parked attempt resumes only
        // on the trunk it parked on
        let tip = self.git.fetch_trunk(&self.trunk).map_err(evidence)?;
        // The survey's decision may be stale by the time this pull request is reached.
        o.resumes = None;
        match self.admit(o, &view, &tip) {
            Ok(true) => {
                o.state = ALREADY_LANDED.to_string();
                self.rec.skipped();
                return Ok(());
            }
            Ok(false) => {
                if o.resumes.is_some() {
                    let live = verify_live().map_err(|e| {
                        parked(format!("could not reverify approval before resume: {e:#}"))
                    })?;
                    self.approval_pins = live.pins;
                    self.approved_branch(o, &view)?;
                    let actual = self
                        .git
                        .branch_head(&self.hub.base, &view.branch)
                        .map_err(evidence)?;
                    if actual.as_deref() != Some(view.head.as_str()) {
                        return Err(stopped(
                            "the branch head changed while the resume was being verified",
                        ));
                    }
                    if o.queued_head.as_deref() != Some(view.head.as_str()) {
                        o.signed_head = Some(view.head.clone());
                    }
                }
                self.begin(o, &tip)?;
            }
            Err(stop) => {
                if stop.fin
                    && let Some(pin) = &o.queued_head
                {
                    let order = self.order_of(n, pin);
                    let audit = self.audit_text().map_err(|e| stopped(format!("{e:#}")))?;
                    if spent_by(&audit, &order).is_none() && unended(&audit, &order).is_none() {
                        self.begin(o, &tip)?;
                    }
                }
                return Err(stop);
            }
        }
        // what this run pushed is the head, whatever GitHub's pull request shows a moment later
        let candidate = match prepared {
            Some(s) => s.to_string(),
            None => view.head.clone(),
        };
        self.git.fetch_commit(&candidate).map_err(evidence)?;
        self.proven(n, &candidate, &tip)?;
        let stood = self.stood(n, &candidate, &tip).map_err(evidence)?;
        let resumed_signed =
            o.resumes.is_some() && o.signed_head.as_deref() == Some(candidate.as_str());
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
            Standing::NotCurrent if resumed_signed => {
                return Err(spent(
                    "the recorded restack is no longer current; this needs a new sign",
                ));
            }
            Standing::NotCurrent => {
                let built = self
                    .build(n, &candidate, &tip, &|m: u64| -> Result<bool> {
                        self.landed_on_trunk(m, &tip)
                    })
                    .map_err(|stop| {
                        if stop.unread {
                            parked(stop.detail)
                        } else {
                            stop
                        }
                    })?;
                o.stacked_on = built.stacked_on;
                self.base_is_sound(&view, &built)?;
                o.detail = built.stat.clone();
                let s = self.sign_and_push(o, &view, &candidate, &tip, &built)?;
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
        self.wait_for_checks(o, &new)?;
        let again = self.hub.view(n).map_err(evidence)?;
        self.approved_branch(o, &again)?;
        if again.draft {
            self.mark_ready(n, &again)?;
            eprintln!("{n}: waiting 15 seconds for GitHub to start the checks of the ready pull request");
            self.sleeper.sleep(15);
            self.wait_for_checks(o, &new)?;
        }
        self.wait_mergeable(n, &new)?;
        // one more reading, for a check that started while GitHub was deciding
        self.wait_for_checks(o, &new)?;
        // the merge goes where the pull request points: read that once more
        let last = self.hub.view(n).map_err(evidence)?;
        self.approved_branch(o, &last)?;
        if last.base != self.trunk {
            return Err(stopped(format!(
                "its base is {} just before the merge, not {}. It is not merged; the signed commit stays on its branch",
                last.base, self.trunk
            )));
        }
        if o.resumes.is_some() {
            let now = self.git.fetch_trunk(&self.trunk).map_err(evidence)?;
            if now != tip {
                return Err(spent(
                    "trunk moved while the land resumed; this needs a new sign",
                ));
            }
            let live = verify_live()
                .map_err(|e| parked(format!("could not reverify approval before merge: {e:#}")))?;
            self.approval_pins = live.pins;
            self.approved_branch(o, &last)?;
        }
        if let Some(pin) = &o.queued_head {
            let order = self.order_of(n, pin);
            self.audit_text().map_err(evidence)?;
            let file = self.state.join("land.jsonl");
            write_record(
                &file,
                &json!({
                    "time": utc(now()),
                    "repo": self.hub.repo,
                    "pr": n,
                    "event": "attempt-merging",
                    "order": order,
                    "root": root_of(&self.records, n, pin),
                    "approved": self.approved,
                    "approval": self.audit_approval(),
                    "attempt": self.begun[&order],
                }),
            )
            .with_context(|| format!("write {}", file.display()))
            .map_err(evidence)?;
        }
        if let Some(became) = self.merge(n, &new)? {
            self.merged_as.insert(n, became);
        }
        o.state = LANDED.to_string();
        self.rec.landed();
        self.audit_after(n, "merged", &o.head, &new, "");
        eprintln!("{n}: landed on {}", self.trunk);
        Ok(())
    }

    /// The whole run. A dry run is the survey alone; `--apply` signs ahead in the survey (unless
    /// `one_at_a_time`), then lands one pull request at a time and stops at the first that fails.
    fn go(
        &mut self,
        queue: &Queue,
        apply: bool,
        one_at_a_time: bool,
        verify_live: &dyn Fn() -> Result<VerifiedApproval>,
    ) -> Result<Vec<Outcome>> {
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
                // an order the survey began (it signed ahead, or tried to) and the loop does not
                // reach gets its verdict here: with a signed commit it is parked, so the next run
                // resumes it only under the same words, on the same commit and trunk; without one
                // it stands, not final
                let outcome = if o.signed_head.is_some() {
                    PARKED
                } else {
                    o.state.as_str()
                };
                if let Err(e) = self.attempt_as(o, outcome, false) {
                    self.tell(o);
                    return Err(e);
                }
            } else if o.state != ALREADY_LANDED {
                let done = self.land_one(o, ahead.map(String::as_str), verify_live);
                let fin = match done {
                    Ok(()) => true,
                    Err(stop) => {
                        o.state = stop.state.to_string();
                        o.detail = stop.detail;
                        halted = true;
                        stop.fin
                    }
                };
                // the verdict is written before it is said: one that cannot be written fails
                // the run, after its line
                if let Err(e) = self.attempt(o, fin) {
                    self.tell(o);
                    return Err(e);
                }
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
pub fn run(args: &[String]) -> Result<bool> {
    let rec = std::rc::Rc::new(Recorder::new(args.iter().any(|a| a == "--apply")));
    // a panic still ends the record ("stopped"), then goes on as a panic
    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_recorded(args, &rec)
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
    approval_id(args, true)?;
    for f in ["--queue", "--prs", "--github-repo", "--chitin"] {
        crate::valued(args, f)?;
    }
    let queue = load_queue(args)?;
    runs::refuse_if_live(&queue.repo)?;
    // only a check, for an early message: let go at once, as the detached run takes the lock
    drop(runs::lock_repo(&queue.repo)?);
    runs::start_detached()
}

fn run_recorded(args: &[String], rec: &std::rc::Rc<Recorder>) -> Result<bool> {
    let has = |f: &str| args.iter().any(|a| a == f);
    let apply = has("--apply");
    let id = approval_id(args, apply)?;
    let chitin = crate::chitin_binary(args)?;
    for f in [
        "--queue",
        "--prs",
        "--github-repo",
        "--github",
        "--state",
        "--heads-from",
        "--signer",
        "--approval",
        "--lander-sha256",
        "--check-ceiling",
    ] {
        crate::valued(args, f)?;
    }
    for flag in ["--check-ceiling", "--lander-sha256"] {
        if args.iter().filter(|arg| arg.as_str() == flag).count() > 1 {
            bail!("give {flag} once; nothing was done");
        }
    }
    let approved = id.map(str::to_string);
    let check_ceiling = if has("--check-ceiling") {
        parse_ceiling(&crate::arg(args, "--check-ceiling", ""))?
    } else {
        match std::env::var("CAKE_LAND_CHECK_CEILING") {
            Ok(value) => parse_ceiling(&value)?,
            Err(std::env::VarError::NotPresent) => CHECK_SECS,
            Err(e) => return Err(e).context("read CAKE_LAND_CHECK_CEILING"),
        }
    };
    let lander_sha256 = has("--lander-sha256").then(|| crate::arg(args, "--lander-sha256", ""));
    if let Some(hash) = &lander_sha256
        && (hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        bail!("--lander-sha256 needs a 64-hex digest");
    }
    let signer = signer_of(&crate::arg(args, "--signer", "git"))?;
    // the flags of the slice landing mean nothing here, and must not be read as agreed to
    for f in [
        "--plan",
        "--pins",
        "--accept-failed",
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
    let approval = id
        .map(|id| verify_approval(&chitin, id, &queue))
        .transpose()?;
    if let Some(verified) = &approval {
        rec.approval(verified.identity.clone());
        if !apply && !has("--json") {
            eprintln!(
                "approval {} verified by chitin{}",
                verified.identity.id,
                verified
                    .identity
                    .signer
                    .as_ref()
                    .map_or_else(String::new, |s| format!(" (signed by {s})"))
            );
        }
    }
    let (identity, pins) = approval.map_or((None, None), |a| (Some(a.identity), a.pins));
    let github = crate::github_base(args);
    let state = if has("--state") {
        PathBuf::from(crate::arg(args, "--state", ""))
    } else {
        default_state(&queue.repo)?
    };
    // the signed commit is pushed to github.com: gh must read and merge there too
    if let Some(host) = other_host(&github, std::env::var("GH_HOST").ok().as_deref()) {
        bail!(
            "GH_HOST is {host}: cake land pushes to github.com, and would read the pull requests and merge on {host}. Unset GH_HOST; nothing was done"
        );
    }
    // --heads-from FILE (repeatable): the landing script's record of the heads it landed
    let mut script_heads: Vec<(u64, String)> = vec![];
    for w in args.windows(2).filter(|w| w[0] == "--heads-from") {
        let text = std::fs::read_to_string(&w[1]).with_context(|| format!("read {}", w[1]))?;
        script_heads.extend(parse_script_heads(&text).with_context(|| w[1].clone())?);
    }
    std::fs::create_dir_all(&state).with_context(|| format!("create {}", state.display()))?;
    // absolute from here on: git runs inside the clone, where a relative path means another file
    let state = state
        .canonicalize()
        .with_context(|| format!("resolve {}", state.display()))?;
    // one run per state directory, a dry run included (it fetches into the clone)
    let _lock = Lock::take(&state)?;
    let hub = Hub {
        base: github.clone(),
        repo: queue.repo.clone(),
    };
    // the trunk is what GitHub says it is, never assumed
    let trunk_name = cake_gh::client::default_branch(&github, &queue.repo)?;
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
        let repository = hub.get(&format!("/repos/{}", queue.repo))?;
        // (a JSON pointer, so this file holds no quoted git verb: the trunk guard's tripwire
        // looks for one in every source file)
        if repository.pointer("/permissions/push") != Some(&Value::Bool(true)) {
            bail!(
                "the account gh acts as may not push to {} (GitHub's permissions.push is not true), so a signed commit could not be sent: check `gh auth status`. Nothing was signed",
                queue.repo
            );
        }
    }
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
    let records = match std::fs::read_to_string(&heads_file) {
        Ok(text) => parse_heads(&text).with_context(|| format!("read {}", heads_file.display()))?,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && heads_file
                    .symlink_metadata()
                    .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
        {
            vec![]
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", heads_file.display())),
    };
    let mut heads: Vec<(u64, String)> =
        records.iter().map(|r| (r.pr, r.original.clone())).collect();
    heads.extend(script_heads);
    let as_json = has("--json");
    // the words that define this land, each pin exactly as it was written (not trimmed, not
    // lowercased, not replaced by the head its chain starts at): a parked land resumes only under
    // the same words, compared as strings
    let mut exact_checks = required.clone();
    exact_checks.sort();
    let exact_pins: Vec<String> = queue
        .prs
        .iter()
        .map(|e| match &e.pin {
            Some(h) => format!("{}@{h}", e.number),
            None => e.number.to_string(),
        })
        .collect();
    let terms = json!({
        "repo": queue.repo,
        "prs": exact_pins,
        "trunk": trunk_name,
        "signer": crate::arg(args, "--signer", "git"),
        "approved": approved.as_deref(),
        "lander_sha256": lander_sha256.as_deref(),
        "required": exact_checks,
    });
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
        merged_as: BTreeMap::new(),
        rec: rec.clone(),
        under: id.map(str::to_string),
        approval_signer: identity.as_ref().and_then(|a| a.signer.clone()),
        approval_pins: pins,
        signer,
        viewer,
        approved,
        check_ceiling,
        begun: BTreeMap::new(),
        terms,
        held: BTreeMap::new(),
    };
    let prs = land.go(&queue, apply, has("--one-at-a-time"), &|| {
        let id = id.context("resume requires --approval")?;
        verify_approval(&chitin, id, &queue)
    })?;
    let report = Report {
        repo: queue.repo.clone(),
        trunk: trunk_name,
        why: queue.why.clone(),
        apply,
        prs,
        approval: identity,
    };
    // Mark the sign once the queue has completed, so a partially landed queue can resume.
    if apply
        && report.ok()
        && report.prs.iter().any(|o| o.state == LANDED)
        && let Some(id) = id
        && let Err(e) = mark_ran(&chitin, id)
    {
        let warning = format!("landed under approval {id}, but could not mark it ran: {e:#}");
        eprintln!("{warning}");
        rec.approval_mark_error(warning);
    }
    if as_json {
        crate::out(&format!("{}\n", serde_json::to_value(&report)?));
    } else if !apply {
        // each pull request's line was printed when it was known; the last line of a dry run
        // names the exact command that acts, pinned to the heads this dry run read. A head the
        // words pinned (`--prs N@S`, a queue's head, `--at`) is kept as pinned, even when it is a
        // restack of an earlier head: the order is looked up by the head its chain starts at
        // (`root_of`, in `order_of`), never by rewriting the pin, which would conflict with it
        let read: Vec<(u64, String)> = report
            .prs
            .iter()
            .filter(|o| o.state != LANDED && o.state != ALREADY_LANDED)
            .map(|o| {
                let pinned = queue
                    .prs
                    .iter()
                    .find(|e| e.number == o.number)
                    .and_then(|e| e.pin.clone());
                (o.number, pinned.unwrap_or_else(|| o.head.clone()))
            })
            .collect();
        let mut command_args = args.to_vec();
        if id.is_none() {
            command_args.extend(["--approval".to_string(), "<intent id>".to_string()]);
        }
        crate::out(&format!(
            "dry run: nothing was signed, pushed or merged; to act: {}\n",
            apply_command(&command_args, &read)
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

    #[test]
    fn land_push_diagnosis_uses_rest() {
        use crate::remote_refs::tests::{Fixture, REPO};

        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/topic", sha);
        });
        let git = Git(test.path().to_path_buf());
        assert!(git.branch_moved(&test.github, "topic", A));
        assert!(!git.branch_moved(&test.github, "topic", &test.sha));
        assert!(git.branch_moved(&test.github, "removed", &test.sha));
        test.git(&[
            "remote",
            "set-url",
            "origin",
            "git@github.com:example/unreadable.git",
        ]);
        assert!(!git.branch_moved(&test.github, "topic", A));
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
                    head: None,
                    pin: None
                },
                Entry {
                    number: 217,
                    why: None,
                    head: None,
                    pin: None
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
            parse_script_heads(&format!("226 {A}\n\n217 {B} {C}\n")).unwrap(),
            [(226, A.to_string()), (217, B.to_string())]
        );
        for bad in [format!("226\n"), format!("x {A}\n"), format!("226 abc\n")] {
            assert!(parse_script_heads(&bad).is_err(), "{bad:?}");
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
        let got = stacked_base(&heads, 229, &mut |h| Ok(h == A || h == B), &mut |h| {
            Ok(count(h))
        })
        .unwrap();
        assert_eq!(got, Some((217, B.to_string())));
        // nothing it contains: it stands on the trunk
        assert_eq!(
            stacked_base(&heads, 229, &mut |_| Ok(false), &mut |h| Ok(count(h))).unwrap(),
            None
        );
        // a pull request is never stacked on its own earlier head
        assert_eq!(
            stacked_base(&heads, 232, &mut |h| Ok(h == C), &mut |h| Ok(count(h))).unwrap(),
            None
        );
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
    fn check_ceiling_accepts_seconds_minutes_and_hours_up_to_a_day() {
        for (raw, seconds) in [("7", 7), ("9s", 9), ("4m", 240), ("24h", 86400)] {
            assert_eq!(parse_ceiling(raw).unwrap(), seconds);
        }
        for raw in ["0", "", "25h", "86401s", "1d", "18446744073709551615h"] {
            assert!(parse_ceiling(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn a_failed_required_check_stops_at_once_and_a_cancelled_one_waits_to_the_ceiling() {
        let mut w = Watch::default();
        let red = [run_of("test", "completed", "success"), run_of("unit", "completed", "failure")];
        assert_eq!(
            w.read(&red, &need(&["test", "unit"])),
            Reading::Failed("a check failed: unit=failure".to_string())
        );
        let gone = [run_of("test", "completed", "cancelled")];
        let mut w = Watch::default();
        for t in [0, 60, 120] {
            w.elapsed = t;
            assert_eq!(w.read(&gone, &need(&["test"])), Reading::Wait);
        }
        w.elapsed = 121;
        assert_eq!(w.read(&gone, &need(&["test"])), Reading::Wait);
        w.elapsed = CHECK_SECS;
        assert!(matches!(
            w.read(&gone, &need(&["test"])),
            Reading::Parked(_)
        ));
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
        // never re-run: the deadline says so by name, and it is not final
        let mut w = Watch::default();
        w.elapsed = CHECK_SECS;
        let Reading::Parked(e) = w.read(&timed, &need(&["draft-gate"])) else { panic!() };
        assert!(e.contains("cancelled by their job timeout and not re-run: draft-gate"), "{e}");
        // a re-run that fails is a failure
        let red = [run_of("draft-gate", "completed", "failure")];
        assert!(matches!(Watch::default().read(&red, &[]), Reading::Failed(_)));
    }

    #[test]
    fn a_run_the_runner_killed_waits_for_a_re_run_and_too_many_are_final() {
        let oom = serde_json::json!([{ "message": "Process completed with exit code 137." }]);
        let one = serde_json::json!([{ "message": "Process completed with exit code 1." }]);
        assert_eq!(infra_end("failure", &oom), Some(KILLED_BY_RUNNER));
        assert_eq!(infra_end("failure", &one), None);
        assert_eq!(infra_end("cancelled", &oom), None);
        let t = serde_json::json!([{ "message": "The job running on runner r has exceeded the maximum execution time of 2 minutes." }]);
        assert_eq!(infra_end("cancelled", &t), Some(TIMEOUT_CANCELLED));
        // a failed run with annotations is asked why, too
        let v = serde_json::json!({ "check_runs": [
            { "id": 7, "name": "eval", "conclusion": "failure", "output": { "annotations_count": 1 } },
        ]});
        assert_eq!(ended_with_annotations(&v), [(7, "eval".to_string(), "failure".to_string())]);
        // killed: pending until a re-run concludes, parked at the deadline
        let killed = [run_of("eval", "completed", KILLED_BY_RUNNER)];
        let mut w = Watch::default();
        assert_eq!(w.read(&killed, &need(&["eval"])), Reading::Wait);
        w.elapsed = CHECK_SECS;
        let Reading::Parked(e) = w.read(&killed, &need(&["eval"])) else { panic!() };
        assert!(e.contains("killed by the runner and not re-run: eval"), "{e}");
        // one more than the bound: a failure, final
        let often = [run_of("eval", "completed", INFRA_TOO_OFTEN)];
        assert!(matches!(Watch::default().read(&often, &[]), Reading::Failed(_)));
        // the runs ended by the infrastructure are counted per head from the record
        let h = "a".repeat(40);
        let audit = [
            json!({"event": "infra-ended", "head": h, "run": 1}),
            json!({"event": "infra-ended", "head": h, "run": 1}),
            json!({"event": "infra-ended", "head": "b".repeat(40), "run": 2}),
            json!({"event": "infra-ended", "head": h, "run": 3}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        assert_eq!(infra_runs_of(&audit, &h).into_iter().collect::<Vec<_>>(), [(1, false), (3, false)]);
        // ids out of order (30, 20, 10): the third written is past the bound, whatever its id,
        // and a reread keeps the verdict recorded with each run
        let lines = |vs: &[Value]| vs.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        let recorded = lines(&[
            json!({"event": "infra-ended", "head": h, "run": 30, "over": false}),
            json!({"event": "infra-ended", "head": h, "run": 20, "over": false}),
            json!({"event": "infra-ended", "head": h, "run": 10, "over": true}),
        ]);
        let seen = infra_runs_of(&recorded, &h);
        assert_eq!(seen.get(&10), Some(&true));
        assert_eq!(seen.get(&20), Some(&false));
        assert_eq!(seen.get(&30), Some(&false));
        // written before `over` was: judged by the order written, not by id
        let unmarked = lines(&[
            json!({"event": "infra-ended", "head": h, "run": 30}),
            json!({"event": "infra-ended", "head": h, "run": 20}),
            json!({"event": "infra-ended", "head": h, "run": 10}),
        ]);
        assert_eq!(infra_runs_of(&unmarked, &h), infra_runs_of(&recorded, &h));
    }

    #[test]
    fn only_a_check_that_concluded_on_the_change_ends_the_wait_final() {
        let ask = |runs: Vec<Run>| {
            wait_checks(&mut || Ok(runs.clone()), &need(&["test"]), &mut |s| s).unwrap_err()
        };
        // a real failure: final, the order is spent
        let e = ask(vec![run_of("test", "completed", "failure")]);
        assert_eq!((e.fin, e.why.as_str()), (true, "a check failed: test=failure"));
        // cancelled and never run again: no verdict on the change
        let e = ask(vec![run_of("test", "completed", "cancelled")]);
        assert!(
            !e.fin
                && e.why
                    .contains("a check was cancelled and not run again: test"),
            "{e:?}"
        );
        // cancelled by its job's timeout, never re-run: parked at the deadline
        let e = ask(vec![run_of("test", "completed", TIMEOUT_CANCELLED)]);
        assert!(!e.fin && e.why.contains("not re-run: test"), "{e:?}");
        // re-run after the timeout, and the re-run fails: the newest run is the verdict, final
        let e = ask(vec![run_of("test", "completed", "failure")]);
        assert!(e.fin, "{e:?}");
    }

    #[test]
    fn a_parked_attempt_resumes_only_with_its_words_and_on_its_signed_commit() {
        let trunk = "4".repeat(40);
        let pinned = "ab".repeat(20);
        let terms = json!({"repo": "o/r", "prs": [format!("7@{pinned}")], "trunk": "main", "signer": "git", "approved": null});
        let parked = json!({"event": "attempt", "outcome": PARKED, "final": false, "signed_head": B, "onto": trunk, "terms": terms});
        assert_eq!(resumes(&parked, &terms, B, &trunk), Ok(()));
        // another commit on the branch
        let e = resumes(&parked, &terms, C, &trunk).unwrap_err();
        assert!(e.contains("not the commit it parked on"), "{e}");
        // other words: each difference is named
        let mut other = terms.clone();
        other["signer"] = json!("github");
        other["approved"] = json!("sign-2");
        let e = resumes(&parked, &other, B, &trunk).unwrap_err();
        assert!(e.contains("signer was \"git\" and is \"github\""), "{e}");
        assert!(e.contains("approved was null"), "{e}");
        assert!(!e.contains("repo"), "{e}");
        // a pin is compared as it was written: the same head in capitals, or a prefix, is not it
        for pin in [
            format!("7@{}", pinned.to_ascii_uppercase()),
            format!("7@{}", &pinned[..12]),
        ] {
            let mut other = terms.clone();
            other["prs"] = json!([pin]);
            let e = resumes(&parked, &other, B, &trunk).unwrap_err();
            assert!(e.contains("prs was"), "{e}");
        }
        // the trunk moved since it parked: a resume would sign a replacement, so it is refused
        let e = resumes(&parked, &terms, B, C).unwrap_err();
        assert!(e.contains("trunk moved since the land parked"), "{e}");
        assert!(e.contains("needs a new sign"), "{e}");
        // parked without the trunk commit, or without its words: refused, not let through
        let mut no_onto = parked.clone();
        no_onto["onto"] = json!("");
        let e = resumes(&no_onto, &terms, B, &trunk).unwrap_err();
        assert!(e.contains("trunk commit it parked on was not recorded"), "{e}");
        let bare = json!({"outcome": PARKED, "final": false, "signed_head": ""});
        let e = resumes(&bare, &other, C, &trunk).unwrap_err();
        assert!(e.contains("words it parked with were not recorded"), "{e}");
        // stopped, not final: asked all the same (a verdict that is not parked loosens nothing)
        let stopped = json!({"outcome": STOPPED, "final": false, "signed_head": B, "terms": terms});
        let e = resumes(&stopped, &other, C, &trunk).unwrap_err();
        assert!(e.contains("signer was"), "{e}");
        assert!(e.contains("not the commit it parked on"), "{e}");
        assert!(
            e.contains("trunk commit it parked on was not recorded"),
            "{e}"
        );
        // the first attempt that signed holds the order: a later one with no signed commit does
        // not replace it
        let lines = |vs: &[Value]| {
            vs.iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let audit = lines(&[
            json!({"event": "attempt-begun", "order": "x", "attempt": 1}),
            json!({"event": "attempt", "order": "x", "attempt": 1, "final": false, "signed_head": ""}),
            json!({"event": "attempt-begun", "order": "x", "attempt": 2}),
            json!({"event": "attempt", "order": "x", "attempt": 2, "final": false, "signed_head": B, "onto": trunk}),
            json!({"event": "attempt-begun", "order": "x", "attempt": 3}),
            json!({"event": "attempt", "order": "x", "attempt": 3, "final": false, "signed_head": ""}),
        ]);
        let held = order_history(&audit, "x").unwrap().unwrap();
        assert_eq!(held["attempt"], 2);
        assert_eq!(held["signed_head"], B);
        assert_eq!(order_history(&audit, "y"), Ok(None));
    }

    /// The Codex finding on cake#424: a resume that parked, then stopped on a merge timeout (not
    /// final), wrote the last verdict; read from the last line alone, its trunk was not asked,
    /// and a run after the trunk moved signed again. Read from the whole history, the first
    /// signed attempt holds every later one.
    #[test]
    fn an_order_is_held_to_its_first_signed_attempt_whatever_its_last_verdict_says() {
        let trunk = "4".repeat(40);
        let terms = json!({"repo": "o/r", "prs": [format!("7@{A}")], "trunk": "main", "signer": "git", "approved": null});
        let lines = |vs: &[Value]| {
            vs.iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let begun = |n: u64| json!({"event": "attempt-begun", "order": "x", "attempt": n});
        let commit = |c: &str| Some(c.to_string()).filter(|c| !c.is_empty());
        let verdict = |n: u64, outcome: &str, fin: bool, head: &str, onto: &str, terms: &Value| json!({"event": "attempt", "order": "x", "attempt": n, "outcome": outcome, "final": fin, "signed_head": commit(head), "onto": commit(onto), "terms": terms});
        assert_eq!(order_history("", "x"), Ok(None));
        // begun and not ended: no verdict holds it yet
        assert_eq!(order_history(&lines(&[begun(1)]), "x"), Ok(None));
        let history = [
            begun(1),
            verdict(1, PARKED, false, B, &trunk, &terms),
            // a line of another order, and a refusal's own line, which names no order
            json!({"event": "attempt-begun", "order": "y", "attempt": 1}),
            json!({"event": "stopped", "head": A}),
            begun(2),
            verdict(2, STOPPED, false, B, &trunk, &terms),
        ];
        let held = order_history(&lines(&history), "x").unwrap().unwrap();
        assert_eq!(held["attempt"], 1);
        assert_eq!(held["signed_head"], B);
        assert_eq!(held["onto"], trunk.as_str());
        assert_eq!(held["terms"], terms);
        // the last verdict is a stop, not final: the trunk is asked all the same
        let e = resumes(&held, &terms, B, C).unwrap_err();
        assert!(e.contains("trunk moved since the land parked"), "{e}");
        assert!(e.contains("needs a new sign"), "{e}");
        assert_eq!(resumes(&held, &terms, B, &trunk), Ok(()));
        // a refused resume that wrote no signed commit, nor `onto`, loosens nothing either
        let mut more = history.to_vec();
        more.push(begun(3));
        more.push(verdict(3, STOPPED, false, "", "", &terms));
        let held = order_history(&lines(&more), "x").unwrap().unwrap();
        assert_eq!(
            (held["attempt"].as_u64(), held["onto"].as_str()),
            (Some(1), Some(trunk.as_str()))
        );
        // a commit an attempt signed and died before pushing holds nothing: the attempt that
        // resumes it signs again under the same sign, and its verdict is the first that signed
        let resigned = [
            begun(1),
            json!({"event": "attempt-signed", "order": "x", "attempt": 1, "signed_head": B}),
            begun(2),
            json!({"event": "attempt-signed", "order": "x", "attempt": 2, "signed_head": C}),
            verdict(2, PARKED, false, C, &trunk, &terms),
        ];
        let held = order_history(&lines(&resigned), "x").unwrap().unwrap();
        assert_eq!(
            (
                held["attempt"].as_u64(),
                held["signed_head"].as_str(),
                held["last"].as_u64()
            ),
            (Some(2), Some(C), Some(2))
        );
        // a final verdict, then a refusal's own `stopped` line: whole
        let spent = [
            begun(1),
            verdict(1, SPENT, true, "", "", &terms),
            json!({"event": "stopped", "head": A}),
        ];
        assert!(order_history(&lines(&spent), "x").is_ok());
        // an unsigned first attempt holds the words alone
        let held = order_history(
            &lines(&[begun(1), verdict(1, PARKED, false, "", "", &terms)]),
            "x",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (held["attempt"].as_u64(), held["signed_head"].as_str()),
            (Some(1), Some(""))
        );
        let mut other = terms.clone();
        other["prs"] = json!(["7"]);
        assert!(
            resumes(&held, &other, A, &trunk)
                .unwrap_err()
                .contains("prs was")
        );
    }

    #[test]
    fn a_record_of_attempts_that_contradicts_itself_is_refused_by_its_line() {
        let trunk = "4".repeat(40);
        let terms = json!({"repo": "o/r", "prs": ["7"], "trunk": "main", "signer": "git", "approved": null});
        let mut other = terms.clone();
        other["signer"] = json!("github");
        let lines = |vs: &[Value]| {
            vs.iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let begun = |n: u64| json!({"event": "attempt-begun", "order": "x", "attempt": n});
        let commit = |c: &str| Some(c.to_string()).filter(|c| !c.is_empty());
        // a final verdict is a spent one: finality is read from the outcome
        let verdict = |n: u64, fin: bool, head: &str, onto: &str, terms: &Value| json!({"event": "attempt", "order": "x", "attempt": n, "outcome": if fin { SPENT } else { PARKED }, "final": fin, "signed_head": commit(head), "onto": commit(onto), "terms": terms});
        let signed = |n: u64, head: &str| json!({"event": "attempt-signed", "order": "x", "attempt": n, "signed_head": head});
        for (history, says) in [
            (
                vec![verdict(1, false, B, &trunk, &terms)],
                "line 1: a verdict of attempt 1 at its order, and no `attempt-begun`",
            ),
            (
                vec![begun(1), verdict(2, false, "", "", &terms)],
                "line 2: a verdict of attempt 2",
            ),
            (
                vec![begun(1), begun(1)],
                "line 2: attempt 1 at its order is begun a second time",
            ),
            (
                vec![begun(2)],
                "line 1: attempt 2 at its order is begun after attempt 0",
            ),
            (
                vec![begun(1), verdict(1, false, "", "", &terms), begun(3)],
                "line 3: attempt 3 at its order is begun after attempt 1: attempts go up by exactly 1",
            ),
            (
                vec![
                    begun(1),
                    verdict(1, false, "", "", &terms),
                    verdict(1, false, "", "", &terms),
                ],
                "line 3: a second verdict of attempt 1",
            ),
            (
                vec![begun(1), verdict(1, true, "", "", &terms), begun(2)],
                "line 3: a record of its order after its final verdict (attempt 1)",
            ),
            (
                vec![
                    begun(1),
                    verdict(1, false, B, &trunk, &terms),
                    begun(2),
                    verdict(2, false, C, &trunk, &terms),
                ],
                "line 4: attempt 2 records the signed commit 333333333333",
            ),
            (
                vec![
                    begun(1),
                    verdict(1, false, B, &trunk, &terms),
                    begun(2),
                    verdict(2, false, B, C, &terms),
                ],
                "line 4: attempt 2 records `onto` 333333333333",
            ),
            (
                vec![
                    begun(1),
                    verdict(1, false, B, &trunk, &terms),
                    begun(2),
                    verdict(2, false, B, &trunk, &other),
                ],
                "line 4: the words recorded with attempt 2 are not those recorded with attempt 1",
            ),
            (
                vec![begun(1), signed(2, B)],
                "line 2: `attempt-signed` of attempt 2 at its order, which no `attempt-begun`",
            ),
            (
                vec![begun(1), verdict(1, false, "", "", &terms), signed(1, B)],
                "line 3: `attempt-signed` of attempt 1 at its order, which no `attempt-begun` before it began or which already has a verdict",
            ),
            (
                vec![
                    begun(1),
                    verdict(1, false, B, &trunk, &terms),
                    begun(2),
                    signed(2, C),
                ],
                "line 4: attempt 2 records the signed commit 333333333333",
            ),
        ] {
            let e = order_history(&lines(&history), "x").unwrap_err();
            assert!(e.starts_with(says), "{says}: {e}");
            // another order's history is its own
            assert!(order_history(&lines(&history), "y").is_ok());
        }
    }

    #[test]
    fn a_record_of_attempts_is_read_whole_or_refused_by_its_line() {
        let root = "ab".repeat(20);
        let order = order_id("o/r", 7, &root, Some("sign-1"));
        let terms = json!({"repo": "o/r", "prs": [format!("7@{root}")], "trunk": "main", "signer": "git", "approved": "sign-1", "lander_sha256": null, "required": []});
        let sign = json!({"id": "sign-1", "signer": null});
        let begun_v = json!({"time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt-begun", "order": order, "root": root, "approved": "sign-1", "approval": sign, "attempt": 1, "resumes": null, "head": root, "signed_head": null, "onto": C, "terms": terms});
        let ended_v = json!({"time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt", "order": order, "root": root, "approved": "sign-1", "approval": sign, "attempt": 1, "outcome": PARKED, "resumes": null, "check_waits": [], "final": false, "head": root, "signed_head": B, "onto": C, "detail": "", "terms": terms});
        let signed_v = json!({"time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt-signed", "order": order, "root": root, "approved": "sign-1", "approval": sign, "attempt": 1, "signed_head": B});
        let merging_v = json!({"time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "attempt-merging", "order": order, "root": root, "approved": "sign-1", "approval": sign, "attempt": 1});
        let line = |v: &Value| canonical(v).to_string();
        let with = |v: &Value, field: &str, to: Value| {
            let mut v = v.clone();
            if to.is_null() && matches!(field, "attempt" | "order") {
                v.as_object_mut().unwrap().remove(field);
            } else {
                v[field] = to;
            }
            line(&v)
        };
        let (begun, ended) = (line(&begun_v), line(&ended_v));
        assert_eq!(audit_lines(""), Ok(()));
        assert_eq!(audit_lines(&format!("{begun}\n{ended}\n")), Ok(()));
        // empty lines hold no record: let through, at the end and between records
        assert_eq!(audit_lines(&format!("{begun}\n\n\n")), Ok(()));
        assert_eq!(audit_lines(&format!("{begun}\n\n{ended}\n")), Ok(()));
        // a resumed attempt, signed, then at the merge
        let resumed = with(&begun_v, "resumes", json!(1));
        let (signed, merging) = (line(&signed_v), line(&merging_v));
        assert_eq!(
            audit_lines(&format!("{resumed}\n{signed}\n{merging}\n")),
            Ok(())
        );
        // a run with no approval has none in its order
        let bare =
            with(&begun_v, "approved", Value::Null).replace(&format!("/{}\"", "sign-1"), "\"");
        assert_eq!(audit_lines(&bare), Ok(()), "{bare}");
        let a_root = |r: &str| with(&begun_v, "root", json!(r));
        for (text, says) in [
            (
                format!("{begun}\nnot json\n{ended}"),
                "line 2 is not a JSON line",
            ),
            (
                format!("{begun}\n\n{{\"event\"\n{ended}"),
                "line 3 is not a JSON line",
            ),
            (format!("{begun}\n \n{ended}"), "line 2 is not a JSON line"),
            (format!("{begun}\n[1]"), "line 2 is not a record"),
            (
                format!("{begun}\n{{\"order\":\"x\"}}"),
                "line 2 names no event",
            ),
            (
                format!(
                    "{}\n{begun}",
                    with(&begun_v, "event", json!("attempt-ended"))
                ),
                "line 1 has an event this reader does not know",
            ),
            (
                with(&begun_v, "attempt", Value::Null),
                "line 1 (`attempt-begun`) has no `attempt`",
            ),
            (
                with(&begun_v, "order", Value::Null),
                "line 1 (`attempt-begun`) has no `order`",
            ),
            (
                with(&begun_v, "note", json!("x")),
                "line 1 (`attempt-begun`) has a field cake does not write, `note`",
            ),
            (
                with(&ended_v, "final", json!("no")),
                "line 1 (`attempt`) has a `final` that is not of its form (yes/no)",
            ),
            (
                with(&begun_v, "attempt", json!(0)),
                "line 1 (`attempt-begun`) has a `attempt` that is not of its form (number)",
            ),
            (
                with(&begun_v, "attempt", json!(1.0)),
                "line 1 (`attempt-begun`) has a `attempt` that is not of its form (number)",
            ),
            (
                with(&begun_v, "pr", json!("7")),
                "line 1 (`attempt-begun`) has a `pr` that is not of its form (number)",
            ),
            (
                with(&begun_v, "repo", json!("o/r/x")),
                "line 1 (`attempt-begun`) has a `repo` that is not of its form (repo)",
            ),
            (
                with(&begun_v, "time", json!("2026-12-19 00:00:00")),
                "line 1 (`attempt-begun`) has a `time` that is not of its form (time)",
            ),
            (
                with(&begun_v, "approved", json!(" sign-1")),
                "line 1 (`attempt-begun`) has a `approved` that is not of its form (approval or null)",
            ),
            // the order is derived from its own line: an edit of it alone is refused
            (
                with(&begun_v, "order", json!(" ")),
                "line 1 (`attempt-begun`) names the order",
            ),
            (
                with(&begun_v, "order", json!(format!("{order} "))),
                "line 1 (`attempt-begun`) names the order",
            ),
            (
                with(&begun_v, "order", json!(order.to_uppercase())),
                "line 1 (`attempt-begun`) names the order",
            ),
            (
                with(&begun_v, "order", json!(order.replace("o/r", "\u{43e}/r"))),
                "line 1 (`attempt-begun`) names the order",
            ),
            (
                with(
                    &begun_v,
                    "order",
                    json!(order_id("o/r", 8, &root, Some("sign-1"))),
                ),
                "line 1 (`attempt-begun`) names the order",
            ),
            (
                with(&begun_v, "pr", json!(8)),
                "line 1 (`attempt-begun`) names the order",
            ),
            (
                with(&ended_v, "order", json!(" ")),
                "line 1 (`attempt`) names the order",
            ),
            (
                with(&signed_v, "order", json!(" ")),
                "line 1 (`attempt-signed`) names the order",
            ),
            (
                with(&merging_v, "order", json!(format!("{order} "))),
                "line 1 (`attempt-merging`) names the order",
            ),
            (
                with(&signed_v, "signed_head", json!(Value::Null)),
                "line 1 (`attempt-signed`) has a `signed_head` that is not a commit id",
            ),
            (
                with(&begun_v, "approval", json!({"id": "sign-1"})),
                "line 1 (`attempt-begun`) has a `approval` that is not of its form (sign or null)",
            ),
            (
                with(&begun_v, "resumes", json!(0)),
                "line 1 (`attempt-begun`) has a `resumes` that is not of its form (number or null)",
            ),
            (
                with(&ended_v, "check_waits", json!([""])),
                "line 1 (`attempt`) has a `check_waits` that is not of its form (list of words)",
            ),
            // a commit is 40 lowercase hex digits, in every field that holds one
            (
                a_root(&root.to_uppercase()),
                "line 1 (`attempt-begun`) has a `root` that is not a commit id",
            ),
            (
                a_root(&root[..39]),
                "line 1 (`attempt-begun`) has a `root` that is not a commit id",
            ),
            (
                with(&ended_v, "head", json!(root.to_uppercase())),
                "line 1 (`attempt`) has a `head` that is not a commit id",
            ),
            (
                with(&ended_v, "signed_head", json!("")),
                "line 1 (`attempt`) has a `signed_head` that is not a commit id",
            ),
            (
                with(&ended_v, "signed_head", json!("AB".repeat(20))),
                "line 1 (`attempt`) has a `signed_head` that is not a commit id",
            ),
            (
                with(&ended_v, "onto", json!("main")),
                "line 1 (`attempt`) has a `onto` that is not a commit id",
            ),
            (
                with(&ended_v, "outcome", json!("merged")),
                "line 1 (`attempt`) has a `outcome` that is not of its form (outcome)",
            ),
            (
                with(&ended_v, "outcome", json!("")),
                "line 1 (`attempt`) has a `outcome` that is not of its form (outcome)",
            ),
            (
                with(&ended_v, "terms", json!({})),
                "line 1 (`attempt`) has a `terms` that is not of its form (terms)",
            ),
            (
                with(&ended_v, "outcome", json!(LANDED)),
                "line 1 (`attempt`) records `final` false with the outcome `landed`, which is final",
            ),
            (
                with(&ended_v, "final", json!(true)),
                "line 1 (`attempt`) records `final` true with the outcome `parked`, which is not final",
            ),
            // written otherwise than cake writes it
            (
                begun.replace(",\"", ", \""),
                "line 1 (`attempt-begun`) is not written as cake writes it",
            ),
            (
                begun.replacen('{', "{\"attempt\":1,", 1),
                "line 1 (`attempt-begun`) is not written as cake writes it",
            ),
            (
                begun.replace("attempt-begun", "attempt\\u002dbegun"),
                "line 1 (`attempt-begun`) is not written as cake writes it",
            ),
            (
                format!("{begun}\r"),
                "line 1 (`attempt-begun`) is not written as cake writes it",
            ),
        ] {
            let e = audit_lines(&text).unwrap_err();
            assert!(e.starts_with(says), "{says}: {e}");
        }
        // an infra-ended line is read as strictly: its head bounds the re-runs
        let infra_v = json!({"time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "infra-ended", "head": B, "check": "test", "run": 1, "why": KILLED_BY_RUNNER, "over": false});
        assert_eq!(audit_lines(&line(&infra_v)), Ok(()));
        for (text, says) in [
            (
                with(&infra_v, "head", json!(format!(" {B}"))),
                "has a `head` that is not a commit id",
            ),
            (
                with(&infra_v, "head", json!(&B[..39])),
                "has a `head` that is not a commit id",
            ),
            (
                with(&infra_v, "over", json!("no")),
                "has a `over` that is not of its form (yes/no)",
            ),
            (
                with(&infra_v, "why", json!("flaky")),
                "has a `why` that is not of its form (infrastructure end)",
            ),
            (
                with(&infra_v, "run", json!(0)),
                "has a `run` that is not of its form (number)",
            ),
        ] {
            let e = audit_lines(&text).unwrap_err();
            assert!(
                e.starts_with(&format!("line 1 (`infra-ended`) {says}")),
                "{says}: {e}"
            );
        }
        // the story of a land keeps its empty commit for none
        let story = json!({"time": "2026-12-19T00:00:00Z", "repo": "o/r", "pr": 7, "event": "stopped", "head": "", "signed_head": "", "detail": "x", "approval": null});
        assert_eq!(audit_lines(&line(&story)), Ok(()));
        let e = audit_lines(&with(&story, "head", json!(" "))).unwrap_err();
        assert!(
            e.starts_with("line 1 (`stopped`) has a `head` that is not a commit id"),
            "{e}"
        );
    }

    #[test]
    fn an_attempt_begun_and_never_ended_is_found_by_its_order() {
        let order = order_id("o/r", 7, A, None);
        let other = order_id("o/r", 7, A, Some("sign-2"));
        let lines = |vs: &[Value]| vs.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        let audit = lines(&[
            json!({"event": "attempt-begun", "order": order, "attempt": 1}),
            json!({"event": "attempt", "order": order, "attempt": 1, "final": false}),
            json!({"event": "attempt-begun", "order": order, "attempt": 2}),
        ]);
        assert_eq!(unended(&audit, &order).unwrap()["attempt"], 2);
        assert_eq!(unended(&audit, &other), None);
        let audit = format!(
            "{audit}\n{}",
            json!({"event": "attempt", "order": order, "attempt": 2, "final": true})
        );
        assert_eq!(unended(&audit, &order), None);
        assert_eq!(unended("", &order), None);
    }

    #[test]
    fn the_order_is_named_by_its_natural_key_and_spent_only_by_its_final_verdict() {
        let h = "e91524f32b7eab07fd3fa1598dfbb3acd171e551";
        let order = order_id("bdelanghe/home", 2467, h, None);
        assert_eq!(order, format!("idem.is/land/bdelanghe/home/2467@{h}"));
        let other = order_id("bdelanghe/home", 2468, h, None);
        // a new approval of the same head is another order, with its own attempts
        let signed_again = order_id("bdelanghe/home", 2467, h, Some("sign-2"));
        assert_eq!(signed_again, format!("idem.is/land/bdelanghe/home/2467@{h}/sign-2"));
        assert_ne!(signed_again, order);
        let audit = [
            json!({"event": "signed", "order": order}),
            json!({"event": "attempt", "order": order, "final": false}),
            json!({"event": "attempt", "order": other, "final": false}),
            json!({"event": "attempt", "order": order, "final": false}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        // no final attempt: the order stands; the first final one spends it
        assert_eq!(spent_by(&audit, &order), None);
        let audit = format!(
            "{audit}\n{}",
            json!({"event": "attempt", "order": order, "attempt": 3, "outcome": SPENT, "final": true})
        );
        // a `final` that says so is not read: the outcome is
        let edited = format!(
            "{audit}\n{}",
            json!({"event": "attempt", "order": other, "attempt": 1, "outcome": STOPPED, "final": true})
        );
        assert_eq!(spent_by(&edited, &other), None);
        assert_eq!(spent_by(&audit, &order), Some(3));
        assert_eq!(spent_by(&audit, &other), None);
        assert_eq!(spent_by(&audit, &signed_again), None);
        // the order is named by the head the chain of signatures starts at
        let (s1, s2) = ("1".repeat(40), "2".repeat(40));
        let records = [
            Record { pr: 2467, original: h.to_string(), signed: s1.clone() },
            Record { pr: 2467, original: s1.clone(), signed: s2.clone() },
        ];
        assert_eq!(root_of(&records, 2467, &s2), h);
        assert_eq!(root_of(&records, 2467, h), h);
        assert_eq!(root_of(&records, 2468, &s2), s2);
    }

    #[test]
    fn a_parked_line_says_why_as_a_stop_does() {
        let mut o = Outcome::new(&Entry {
            number: 7,
            why: Some("w".to_string()),
            head: None,
            pin: None,
        });
        o.state = PARKED.to_string();
        o.detail = "a check was cancelled and not run again: test".to_string();
        assert_eq!(o.line(), "parked: 7 a check was cancelled and not run again: test");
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
        assert_eq!(
            ended_with_annotations(&v),
            [(1, "draft-gate".to_string(), "cancelled".to_string())]
        );
        let t = serde_json::json!([{ "message": "The job running on runner nix-eval-2 has exceeded the maximum execution time of 2 minutes." }]);
        assert!(is_job_timeout(&t));
        assert!(!is_job_timeout(&serde_json::json!([{ "message": "The operation was canceled." }])));
        assert!(!is_job_timeout(&serde_json::json!({})));
    }

    #[test]
    fn the_wait_for_checks_uses_the_injected_sleeper_and_default_ceiling() {
        let running = vec![run_of("test", "in_progress", "")];
        let mut slept = vec![];
        // a sleeper that waits the whole time asked: one wait to the deadline, then it gives up
        let e = wait_checks(&mut || Ok(running.clone()), &need(&["test"]), &mut |s| {
            slept.push(s);
            s
        })
        .unwrap_err();
        assert!(!e.fin, "{e:?}");
        let e = e.why;
        assert!(e.contains("did not finish in 21600 seconds"), "{e}");
        assert!(e.contains("still running: test"), "{e}");
        assert_eq!(slept, [CHECK_SECS]);
        // Without the doorbell each sleep is capped at the read interval.
        let mut slept = vec![];
        wait_checks(&mut || Ok(running.clone()), &need(&["test"]), &mut |s| {
            let s = s.min(SETTLE_SECS);
            slept.push(s);
            s
        })
        .unwrap_err();
        assert_eq!(slept.len() as u64, CHECK_SECS / SETTLE_SECS);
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
            CHECK_SECS,
            &mut || Ok(()),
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
        assert!(!e.fin, "{e:?}");
        let e = e.why;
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
            pin: None,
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
            approval: None,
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
            approval: None,
            prs: states
                .iter()
                .map(|s| {
                    let mut o = Outcome::new(&Entry {
                        number: 1,
                        why: None,
                        head: None,
                        pin: None,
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
