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

use crate::land_block::{self, LandBlock, Mode};
use crate::runs::{self, LandApproval, Recorder};

pub const LANDED: &str = "landed";
pub const ALREADY_LANDED: &str = "already-landed";
pub const WOULD_LAND: &str = "would-land";
pub const WOULD_SIGN: &str = "would-sign";
pub const SIGNED_WAITING: &str = "signed-waiting";
pub const CONFLICT: &str = "conflict";
pub const STOPPED: &str = "stopped";
pub const NOT_REACHED: &str = "not-reached";

const USAGE: &str = "usage: cake land --queue <file.toml> [--approval ID] [--chitin PATH] [--apply] [--one-at-a-time] [--json] [--state DIR] [--heads-from FILE]... [--at N@HEAD,...] [--signer git|github] [--github gh]\n       cake land --github-repo owner/name --prs 218,219@<head commit> [--approval ID] [--chitin PATH] [--apply] [--one-at-a-time] [--json] [--state DIR] [--heads-from FILE]... [--at N@HEAD,...] [--signer git|github] [--github gh]\n\n--approval ID: Bobby's sign. Its text ends in one block, and nothing follows it, not even a line end:\n  cake-land/v1\n  approval: ID\n  operation: land\n  mode: stacked|one-at-a-time\n  lander-sha256: <64 hex>\n  expires: YYYY-MM-DDTHH:MM:SSZ\n  pin: owner/name#N@<40 hex>   (one per pull request, in queue order)\n  end cake-land/v1\nEach field is checked by equality: the id, land, this run's mode, a time before expires, and exactly the queue's pins in its order. The pins record and chitin's reading of the block must match too. Every pin is read fresh from GitHub, open or merged at its head, before the spend and again after it. After the spend the land goes by the pins record read back, branch included. Every write (the push, each scratch-branch write, the repoint, the ready mark, the merge) takes a proof made just before it: the sign not void, its pins record running and not expired, its signed block not expired, the head the pin or a commit this run signed, and no other live sign pinning the branch or the head. Under --approval no heads record or --heads-from chooses a merge base, and a signed text cake has spent once (CAKE_SPENT_SIGNS) is refused. A dry run makes every check but the spend. A stop after the spend costs the sign. The limits are in docs/reference.md, \"Stated limits of --approval\".";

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
    /// chitin#273: on a spend, who spent it (`{executor, at}`); cake's spend names `cake-land`
    consumed: Option<Consumed>,
    /// chitin#273: true only on a successful `--consume`; a read-only verify never authorizes
    authorizes: Option<bool>,
    /// chitin#273: the `cake-land/v1` block as chitin read it from the signed text
    block: Option<VerdictBlock>,
    /// chitin#273: the ledger the sign is verified and spent in; only
    /// [`cake_core::chitin_ledger::LEDGER`] is taken, never a fallback
    ledger: Option<String>,
}

#[derive(Deserialize)]
struct Consumed {
    executor: String,
}

/// chitin's reading of the block (chitin#273, src/land-block.ts), in its field order.
#[derive(Deserialize, Debug, PartialEq)]
struct VerdictBlock {
    approval: String,
    mode: String,
    lander_sha256: String,
    expires: String,
    pins: Vec<VerdictPin>,
}

#[derive(Deserialize, Debug, PartialEq)]
struct VerdictPin {
    repo: String,
    pr: u64,
    sha: String,
}

/// chitin's reading of the block must equal cake's own, field by field, in order: two readers
/// of one signed text that disagree on what it binds land nothing.
fn block_agrees(id: &str, theirs: Option<&VerdictBlock>, mine: &LandBlock) -> Result<()> {
    let Some(c) = theirs else {
        bail!(
            "approval {id}: chitin's verdict carries no cake-land/v1 block (chitin#273), so cake cannot see that chitin read the block it lands"
        );
    };
    let differs = |field: &str, a: &str, b: &str| {
        anyhow::anyhow!(
            "approval {id}: chitin reads the block's {field} as {a}, and cake reads {b}: they must read one block alike"
        )
    };
    let fields = [
        ("approval", c.approval.as_str(), mine.approval.as_str()),
        ("mode", c.mode.as_str(), mine.mode.word()),
        ("lander-sha256", c.lander_sha256.as_str(), mine.lander_sha256.as_str()),
        ("expires", c.expires.as_str(), mine.expires.as_str()),
    ];
    for (field, a, b) in fields {
        if a != b {
            return Err(differs(field, a, b));
        }
    }
    let words = |pins: Vec<String>| pins.join(", ");
    let theirs: Vec<String> = c
        .pins
        .iter()
        .map(|p| format!("{}#{}@{}", p.repo, p.pr, p.sha))
        .collect();
    let ours: Vec<String> = mine
        .pins
        .iter()
        .map(|(n, h)| format!("{}#{n}@{h}", mine.repo))
        .collect();
    if theirs != ours {
        return Err(differs("pins", &words(theirs), &words(ours)));
    }
    Ok(())
}

struct VerifiedApproval {
    identity: LandApproval,
    pins: Option<Vec<sign_lock::Pin>>,
    text_sha256: String,
    /// the block cake read from the verified text
    block: LandBlock,
}

/// The queue as a sign must pin it: (pull request, head), in landing order.
fn queue_pins(queue: &Queue) -> Vec<(u64, String)> {
    queue
        .prs
        .iter()
        .map(|e| (e.number, e.head.clone().unwrap_or_default()))
        .collect()
}

fn pins_words(repo: &str, pins: &[(u64, String)]) -> String {
    pins.iter()
        .map(|(n, h)| format!("{repo}#{n}@{}", short(h)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What the sign's `cake-land/v1` block must say for this land, each by equality, never a
/// subset: its own id, the operation `land`, the mode this run is in, a lander hash that is well
/// formed (read, never compared: the executor runs only a file whose sha256 equals it), a time
/// before `expires`, and exactly the queue's pull requests at exactly their pinned heads, in the
/// queue's order.
fn block_binds(
    block: &LandBlock,
    id: &str,
    queue: &Queue,
    one_at_a_time: bool,
    now: i64,
) -> Result<()> {
    if block.approval != id {
        bail!(
            "approval {id}: its signed cake-land/v1 block names approval {}: a record filed under another id is not this sign",
            block.approval
        );
    }
    if block.operation != "land" {
        bail!(
            "approval {id}: its signed block's operation is {}, not land",
            block.operation
        );
    }
    let mode = if one_at_a_time {
        Mode::OneAtATime
    } else {
        Mode::Stacked
    };
    if block.mode != mode {
        bail!(
            "approval {id}: the sign is for a {} land, and this run is {}",
            block.mode.word(),
            mode.word()
        );
    }
    if block.lander_sha256.len() != 64 {
        bail!("approval {id}: its signed block has no well-formed lander-sha256");
    }
    if now >= block.expires_at {
        bail!("approval {id}: expired at {}", block.expires);
    }
    if sign_lock::repo_key(&block.repo) != queue.repo {
        bail!(
            "approval {id}: the sign pins {}, and this queue is {}",
            block.repo,
            queue.repo
        );
    }
    let want = queue_pins(queue);
    if block.pins != want {
        bail!(
            "approval {id}: the signed pins are {}, and this land is {}: a sign lands exactly what it pins, in its order",
            pins_words(&block.repo, &block.pins),
            pins_words(&queue.repo, &want)
        );
    }
    Ok(())
}

/// The pins record must pin the same ordered list (repo, pull request, head) as the queue.
fn record_binds(id: &str, pins: &[sign_lock::Pin], queue: &Queue) -> Result<()> {
    let repo = sign_lock::repo_key(&queue.repo);
    let same_repo = pins.iter().all(|p| p.repo == repo);
    let have: Vec<(u64, String)> = pins
        .iter()
        .map(|p| (p.pr.unwrap_or_default(), p.head.clone()))
        .collect();
    let want = queue_pins(queue);
    if !same_repo || have != want {
        bail!(
            "approval {id}: the pins record pins {}, and this land is {}: the record must pin exactly the queue, in its order",
            pins.iter()
                .map(|p| format!("{}#{}@{}", p.repo, p.pr.unwrap_or_default(), short(&p.head)))
                .collect::<Vec<_>>()
                .join(", "),
            pins_words(&queue.repo, &want)
        );
    }
    Ok(())
}

/// The void list, read now: a sign voided at any point refuses from that point on.
fn not_void_now(id: &str) -> Result<()> {
    let (path, void) = crate::approval_void_list()?;
    crate::accept::not_void(&void, &path, id)
}

/// The executor name cake spends a sign under (`chitin intent verify --consume`).
const CONSUMER: &str = "cake-land";

/// chitin's `approved/<id>.json`, in chitin's state directory as chitin/src/paths.ts finds it
/// ([`sign_lock::chitin_state_dir`]: an empty value is unset, a blank one is used as it is).
/// The text is used only if its digest matches the verifier's verdict.
fn approval_text(id: &str) -> Result<String> {
    let state =
        sign_lock::chitin_state_dir().context("cannot locate chitin's approval records")?;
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

fn verify_approval(
    chitin: &str,
    id: &str,
    queue: &Queue,
    one_at_a_time: bool,
) -> Result<VerifiedApproval> {
    not_void_now(id)?;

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
    // chitin#273's one ledger, or nothing: an older chitin reads the block as prose
    cake_core::chitin_ledger::require(verdict.ledger.as_deref(), "read-only verify")
        .map_err(|e| anyhow::anyhow!("approval {id}: {e:#}; nothing was spent"))?;
    match verdict.signer.as_deref() {
        Some(signer) if signer == crate::approvers::BOBBY => {}
        Some(signer) => bail!("approval {id} is from {signer}; cake land needs Bobby's approval"),
        None => bail!("approval {id}: chitin's verdict names no signer; cake land needs Bobby's approval"),
    }

    let text = approval_text(id).with_context(|| format!("read signed text for approval {id}"))?;
    let text_sha256 = cake_core::pins::sha256(&text);
    if verdict.text_sha256.as_deref() != Some(text_sha256.as_str()) {
        bail!("approval {id}: the stored text does not match the text verified by chitin");
    }
    let block = land_block::parse(&text).map_err(|e| {
        anyhow::anyhow!(
            "approval {id}: the signed text has no valid cake-land/v1 block ({e}); cake lands only what such a block pins"
        )
    })?;
    block_binds(&block, id, queue, one_at_a_time, sign_lock::now())?;
    // a read-only verify never authorizes; one that says it does is not a chitin cake trusts
    if verdict.authorizes == Some(true) {
        bail!("approval {id}: chitin's read-only verify says it authorizes; only a spend (--consume) does");
    }
    block_agrees(id, verdict.block.as_ref(), &block)?;

    // The sign executor writes a pins record when it queues a sign; a sign cake cannot see is
    // live is not one it lands under.
    let Some(r) = sign_lock::read(id)? else {
        bail!(
            "approval {id}: no pins record for this sign, so cake cannot see that it is live; \
             the sign executor writes one when it queues the sign"
        );
    };
    // Only an approved sign that no land has begun under: a land spends its sign when it begins
    // (`spend_approval`), so `running` means one already began, and a rerun needs a new sign.
    match r.state.as_str() {
        "approved" => {}
        "pending" => bail!("approval {id}: not approved yet"),
        "running" => bail!(
            "approval {id}: a land already began under this sign (running); a land spends its sign when it begins, so this needs a new sign"
        ),
        _ => bail!("approval {id}: spent or withdrawn ({})", r.state),
    }
    if r.expired {
        bail!("approval {id}: expired");
    }

    record_binds(id, &r.pins, queue)?;

    Ok(VerifiedApproval {
        identity: LandApproval {
            id: id.to_string(),
            signer: verdict.signer,
        },
        pins: Some(r.pins),
        text_sha256,
        block,
    })
}

/// After `pins mark running`: every check [`verify_approval`] made of the sign is made again
/// on what is there now, so a record changed between the verify and the spend is caught. The
/// whole pins record is read back (its state `running`, not expired, the same ordered pins), and
/// the signed text again (the same digest chitin spent, a block that binds this land, a time
/// before `expires`). The record read back must equal the one verified, pin for pin, branch
/// included; the land then goes by the record read back.
fn read_back(
    id: &str,
    queue: &Queue,
    one_at_a_time: bool,
    verified: &VerifiedApproval,
) -> Result<Vec<sign_lock::Pin>> {
    let r = match sign_lock::read(id)? {
        Some(r) => r,
        None => bail!("its pins record is gone"),
    };
    if r.state != "running" || r.expired {
        bail!(
            "its pins record reads {}{}",
            r.state,
            if r.expired { " (expired)" } else { "" }
        );
    }
    record_binds(id, &r.pins, queue)?;
    let key = |p: &sign_lock::Pin| (p.repo.clone(), p.pr, p.head.clone(), p.branch.clone());
    let was: Vec<_> = verified.pins.iter().flatten().map(key).collect();
    let now: Vec<_> = r.pins.iter().map(key).collect();
    if was != now {
        let words = |l: &[(String, Option<u64>, String, Option<String>)]| {
            l.iter()
                .map(|(repo, pr, head, branch)| {
                    format!(
                        "{repo}#{}@{} on {}",
                        pr.unwrap_or_default(),
                        short(head),
                        branch.as_deref().unwrap_or("any branch")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        bail!(
            "its pins record read back pins {}, and the one verified pinned {}: repo, pull request, head and branch must all be the same",
            words(&now),
            words(&was)
        );
    }
    let text = approval_text(id)?;
    if cake_core::pins::sha256(&text) != verified.text_sha256 {
        bail!("its signed text is not the one verified");
    }
    let block = land_block::parse(&text).map_err(|e| anyhow::anyhow!("its signed block: {e}"))?;
    block_binds(&block, id, queue, one_at_a_time, sign_lock::now())?;
    Ok(r.pins)
}

/// Spend the sign at chitin before anything is signed: one land per sign, whatever happens to
/// the land afterwards. A land that is interrupted, fails, parks or crashes after this point
/// needs a new sign; nothing cake keeps locally can start a second land under this one.
///
/// 1. `chitin intent verify <id> --subject ... --consume cake-land`: chitin re-checks the
///    signature, subjects, expiry, withdrawal and a fresh read of the pins, then creates the
///    consume marker exclusively under its per-id lock. A second consume, by anyone, refuses.
///    This is the step that makes the spend once-only; only a spend that says it authorizes,
///    names chitin#273's ledger and names `cake-land` as its executor passes.
/// 2. `chitin pins mark <id> running`, then read the record back: it must say `running`. chitin
///    accepts pending→running and running→running too, so the "only approved" rule is cake's read
///    in [`verify_approval`] just before, not an atomic step at chitin; the consume in 1 is what
///    a racing second land loses on.
///
/// Any failure refuses the land with nothing signed or sent. A failure after 1 leaves the sign
/// spent: it needs a new sign, which is the point.
fn spend_approval(
    chitin: &str,
    id: &str,
    queue: &Queue,
    one_at_a_time: bool,
    verified: &VerifiedApproval,
    rec: &Recorder,
) -> Result<Vec<sign_lock::Pin>> {
    let refuse = |why: String| {
        anyhow::anyhow!(
            "approval {id}: {why}; a land spends its sign when it begins, so this needs a new sign. Nothing was signed"
        )
    };
    let mut consume = Command::new(chitin);
    consume.args(["intent", "verify", id]);
    for e in &queue.prs {
        let head = e.head.as_deref().unwrap_or_default();
        consume.args(["--subject", &format!("git:{head}")]);
    }
    let output = consume
        .args(["--consume", CONSUMER, "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| refuse(format!("chitin could not be run to spend it ({e})")))?;
    let verdict: IntentVerdict = serde_json::from_slice(&output.stdout).map_err(|_| {
        refuse(format!(
            "chitin's answer to the spend cannot be read ({})",
            command_detail(&output)
        ))
    })?;
    if !output.status.success() || !verdict.ok {
        let reason = verdict.reason.unwrap_or_else(|| command_detail(&output));
        return Err(refuse(format!("chitin did not spend it: {reason}")));
    }
    // From here chitin has spent the sign. Every refusal below loses it with nothing landed, so
    // each one says so in the same words. None of them can be checked before the spend: the
    // read-only verify already required chitin#273's ledger, so these fire only when chitin's
    // spend answer contradicts its own verify (another binary, a changed state between the calls).
    let spent = |why: String| {
        anyhow::anyhow!(
            "approval {id}: sign spent, nothing landed, needs a fresh sign: {why}. Nothing was signed; a land spends its sign when it begins, so this needs a new sign"
        )
    };
    if verdict.authorizes != Some(true) {
        return Err(spent(format!(
            "chitin's spend does not say it authorizes (authorizes is {}; chitin#273)",
            verdict
                .authorizes
                .map_or("missing".to_string(), |a| a.to_string())
        )));
    }
    let by = verdict.consumed.as_ref().map(|c| c.executor.as_str());
    if by != Some(CONSUMER) {
        return Err(spent(format!(
            "chitin's spend names the executor {}, not {CONSUMER} (chitin#273's consumed.executor)",
            by.unwrap_or("missing")
        )));
    }
    // spent, but in which ledger: only chitin#273's one ledger is taken, never a fallback
    if let Err(e) = cake_core::chitin_ledger::require(verdict.ledger.as_deref(), "spend") {
        return Err(spent(format!("spent at chitin, but {e:#}")));
    }
    if let Err(e) = block_agrees(id, verdict.block.as_ref(), &verified.block) {
        return Err(spent(format!("spent at chitin, but {e:#}")));
    }
    if verdict.id != id
        || verdict.signer != verified.identity.signer
        || verdict.text_sha256.as_deref() != Some(verified.text_sha256.as_str())
    {
        return Err(spent(
            "chitin spent a sign whose id, signer or text differs from the one verified".into(),
        ));
    }
    // cake's own ledger: a signed text cake has spent once is never spent again, whatever
    // chitin's consume marker and pins record say now (a restored chitin state, an ABA replay)
    if let Err(e) = spend_once(id, &verified.text_sha256) {
        settle(chitin, id, "refused", "cake's spent ledger already holds this signed text", rec);
        return Err(spent(format!("spent at chitin, but {e:#}")));
    }
    // voided after the verify: the void list is read again now that the spend has returned
    if let Err(e) = not_void_now(id) {
        settle(chitin, id, "refused", "voided before cake land began", rec);
        return Err(spent(format!("spent at chitin, but {e:#}")));
    }
    mark(chitin, id, "running", "cake land began")
        .map_err(|e| spent(format!("spent at chitin, but not marked running: {e:#}")))?;
    match read_back(id, queue, one_at_a_time, verified) {
        Ok(pins) => Ok(pins),
        Err(e) => {
            settle(chitin, id, "refused", "cake land refused its sign on the read-back", rec);
            Err(spent(format!("spent at chitin, but {e:#}")))
        }
    }
}

/// cake's ledger of the signed texts it has spent: `CAKE_SPENT_SIGNS`, else
/// `$XDG_STATE_HOME/cake/spent-signs`, else `~/.local/state/cake/spent-signs` (an empty value is
/// unset). One file per text, named by its sha256 and made with `create_new`, so of two lands
/// that spend one text, one makes the file and the other refuses. It lives outside chitin's state,
/// so a restore of chitin's consume marker and pins record does not reopen a spent text; it is
/// written by the same Unix user, so it is no bar to one that restores both.
fn spent_signs_dir() -> Result<PathBuf> {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = set("CAKE_SPENT_SIGNS") {
        return Ok(dir);
    }
    if let Some(xdg) = set("XDG_STATE_HOME") {
        return Ok(xdg.join("cake/spent-signs"));
    }
    sign_lock::home()
        .map(|h| h.join(".local/state/cake/spent-signs"))
        .context("cannot locate cake's spent-signs ledger (no home directory)")
}

/// Record `text_sha256` as spent by sign `id`; refuses a text already recorded.
fn spend_once(id: &str, text_sha256: &str) -> Result<()> {
    if text_sha256.len() != 64 || !text_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("the digest of its signed text is not a sha256");
    }
    let dir = spent_signs_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(text_sha256);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut f) => {
            use std::io::Write as _;
            f.write_all(format!("{id} {}\n", utc(now())).as_bytes())
                .with_context(|| format!("write {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let was = std::fs::read_to_string(&path).unwrap_or_default();
            bail!(
                "cake's spent ledger ({}) already holds its signed text ({}): a signed text is spent once",
                path.display(),
                was.trim()
            )
        }
        Err(e) => Err(e).with_context(|| format!("create {}", path.display())),
    }
}

/// Mark how a land that spent its sign ended. A mark that fails is said and recorded, and changes
/// nothing else: the sign is already spent at chitin, and the record expires on its own.
fn settle(chitin: &str, id: &str, state: &str, why: &str, rec: &Recorder) {
    if let Err(e) = mark(chitin, id, state, why) {
        let warning = format!("approval {id} was spent, but could not be marked {state}: {e:#}");
        eprintln!("{warning}");
        rec.approval_mark_error(warning);
    }
}

/// `chitin pins mark <id> <state> --why <why>`: forward only at chitin.
fn mark(chitin: &str, id: &str, state: &str, why: &str) -> Result<()> {
    let output = Command::new(chitin)
        .args(["pins", "mark", id, state, "--why", why])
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
    fn branch_moved(&self, github: &str, branch: &str, head: &str) -> bool {
        let refs = crate::remote_refs::RemoteRefs::new("origin", github, |args| self.ok(args));
        refs.branch(branch)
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
    /// The one call to GitHub; used by [`Hub::read`] (GET) and [`Hub::write`] (a proof) alone.
    fn call(&self, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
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

    /// A read, with GitHub's status.
    fn read(&self, path: &str) -> Result<(u16, Value)> {
        self.call("GET", path.to_string(), Value::Null)
    }

    /// Every write to GitHub (a ref, a commit, a PATCH, a mutation, a merge): it takes a proof
    /// made just before it for `branch` at `head`, and uses it up.
    fn write(
        &self,
        fresh: proof::Fresh,
        branch: &str,
        head: &str,
        method: &str,
        path: String,
        body: Value,
    ) -> std::result::Result<(u16, Value), Stop> {
        fresh.spend(branch, head)?;
        Ok(self.call(method, path, body)?)
    }

    fn get(&self, path: &str) -> Result<Value> {
        let (st, v) = self.read(path)?;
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

// ---------------------------------------------------------------- the proof a write is fresh

/// The proof every write of a land takes. A write that changes GitHub (`Hub::write`) or pushes
/// (`Land::push_signed`) takes a [`proof::Fresh`] BY VALUE, and [`proof::prove`] is the only
/// function that makes one, so a write without the checks made just before it does not compile,
/// and one proof is one write.
mod proof {
    use super::{Record, Stop, approval_text, land_block, not_void_now, short, sign_lock, stopped};

    /// Proof, made a moment ago, that ONE write to `branch` at `head` may go. Not `Clone`, not
    /// `Copy`, no `Default`; its fields are private to this module and [`prove`] alone makes one.
    #[must_use = "a proof is made for one write: give it to that write"]
    pub(super) struct Fresh {
        branch: String,
        head: String,
        step: String,
    }

    impl Fresh {
        /// Used up by the write it was made for, which must be `branch` at `head`: a proof made
        /// for one branch or head is no proof for another.
        pub(super) fn spend(self, branch: &str, head: &str) -> Result<(), Stop> {
            if self.branch == sign_lock::branch_key(branch)
                && self.head == head.trim().to_ascii_lowercase()
            {
                return Ok(());
            }
            Err(stopped(format!(
                "a proof made {} for {} at {} was offered to a write of {} at {}; nothing was sent",
                self.step,
                self.branch,
                short(&self.head),
                branch,
                short(head)
            )))
        }
    }

    /// The sign a land carries out (`--approval`), as verified: its id and the sha256 of the
    /// signed text chitin verified and spent.
    pub(super) struct Sign<'a> {
        pub(super) id: &'a str,
        pub(super) text_sha256: &'a str,
    }

    /// Everything a write needs, checked at once and read fresh, every time:
    /// - under a sign: the void list does not name it; its pins record reads `running` and has
    ///   not expired; its signed text is still the one verified (sha256), and the block in it
    ///   names this sign and has not expired (`expires`, the signed one, whatever the record
    ///   says); where the sign pins `branch` or `head`, `head` is the pinned head or a commit
    ///   this run signed in its place (`signed_now`); and no OTHER live sign pins `branch`, or
    ///   `head` on any branch ([`sign_lock::refuse_others`]);
    /// - without a sign: no live sign pins `branch`, or `head` on any branch
    ///   ([`sign_lock::refuse`]).
    ///
    /// `head` is what the write leases or writes at: a head that is not a full commit id (one
    /// that could not be known) is refused.
    pub(super) fn prove(
        sign: Option<Sign<'_>>,
        repo: &str,
        signed_now: &[Record],
        step: &str,
        branch: &str,
        head: &str,
    ) -> Result<Fresh, Stop> {
        let head = head.trim().to_ascii_lowercase();
        let branch = sign_lock::branch_key(branch).to_string();
        if branch.is_empty() || !cake_core::trunk::is_commit_id(&head) {
            return Err(stopped(format!(
                "the head of {} is not known {step}, so nothing is written there",
                if branch.is_empty() { "the branch" } else { branch.as_str() }
            )));
        }
        let what = format!("cake land ({step})");
        match sign {
            None => sign_lock::refuse(&what, repo, &branch, &head, None)
                .map_err(|e| stopped(format!("{e:#}")))?,
            Some(s) => {
                let pins = live(&s, step)?;
                let repo_key = sign_lock::repo_key(repo);
                for p in pins.iter().filter(|p| {
                    p.repo == repo_key
                        && (p.branch.as_deref() == Some(branch.as_str()) || p.head == head)
                }) {
                    let replaced = signed_now
                        .iter()
                        .any(|r| Some(r.pr) == p.pr && r.original == p.head && r.signed == head);
                    if p.head != head && !replaced {
                        return Err(stopped(format!(
                            "approval {}: it pins {branch} at {} for #{}, and this write ({step}) is at {}, neither that head nor a commit this run signed in its place; nothing was sent",
                            s.id,
                            short(&p.head),
                            p.pr.unwrap_or_default(),
                            short(&head)
                        )));
                    }
                }
                sign_lock::refuse_others(&what, repo, &branch, &head, s.id)
                    .map_err(|e| stopped(format!("{e:#}")))?;
            }
        }
        Ok(Fresh {
            branch,
            head,
            step: step.to_string(),
        })
    }

    /// The sign is still live, read now: not void, its record `running` and not expired, its
    /// signed text the one verified and its block not expired. The record's pins.
    fn live(s: &Sign<'_>, step: &str) -> Result<Vec<sign_lock::Pin>, Stop> {
        let id = s.id;
        not_void_now(id).map_err(|e| {
            stopped(format!(
                "{e:#}; it was voided during the run, so nothing more is pushed or merged under it ({step})"
            ))
        })?;
        let gone = |why: String| {
            stopped(format!(
                "approval {id}: {why} {step}, so nothing more is pushed or merged under it"
            ))
        };
        let r = match sign_lock::read(id) {
            Ok(Some(r)) if r.state == "running" && !r.expired => r,
            Ok(Some(r)) => {
                return Err(gone(format!(
                    "its pins record reads {}{}",
                    r.state,
                    if r.expired { " (expired)" } else { "" }
                )));
            }
            Ok(None) => return Err(gone("its pins record is gone".to_string())),
            Err(e) => return Err(gone(format!("its pins record cannot be read ({e:#})"))),
        };
        let text = approval_text(id)
            .map_err(|e| gone(format!("its signed text cannot be read ({e:#})")))?;
        if cake_core::pins::sha256(&text) != s.text_sha256 {
            return Err(gone("its signed text is not the one verified".to_string()));
        }
        let block = land_block::parse(&text)
            .map_err(|e| gone(format!("its signed block cannot be read ({e})")))?;
        if block.approval != id {
            return Err(gone(format!(
                "its signed block names approval {}",
                block.approval
            )));
        }
        if sign_lock::now() >= block.expires_at {
            return Err(gone(format!("its signed block expired at {}", block.expires)));
        }
        Ok(r.pins)
    }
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
    /// the commits this run (this Activity) signed: under `--approval`, the only replacements
    /// of a pinned head that `admit` accepts (an earlier run's heads record is not this sign's)
    signed_now: Vec<Record>,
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
    /// the sha256 of the signed text verified (`--approval`): every proof reads the text again
    /// and holds it to this
    approval_sha256: Option<String>,
    /// who signs (`--signer`)
    signer: Signer,
    /// the account gh acts as, with `--signer github` (GitHub signs as it)
    viewer: String,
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
                "approval": self.under.as_ref().map(|id| json!({
                    "id": id, "signer": self.approval_signer,
                })),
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

    /// The proof one write needs ([`proof::prove`]), made now for `branch` at `head`: under
    /// `--approval` every check of the sign (void list, pins record, signed expiry, its pins)
    /// and of every other live sign's lock; without it, the lock alone. The writes that take
    /// one (each by value, so none can be written without it):
    /// - `push_signed`: the git push of the signed commit, after the signature;
    /// - `github_commit`: the stale scratch branch's DELETE, the scratch ref's POST, the
    ///   `createCommitOnBranch` mutation and the cleanup DELETE, each at the scratch branch's
    ///   head (read, or known: the parent, then the commit GitHub made);
    /// - `repoint`: the PATCH of the pull request's base;
    /// - `mark_ready`: the `markPullRequestReadyForReview` mutation;
    /// - `merge`: the PUT merge.
    fn proof(&self, step: &str, branch: &str, head: &str) -> std::result::Result<proof::Fresh, Stop> {
        let sign = match (&self.under, &self.approval_sha256) {
            (Some(id), Some(sha)) => Some(proof::Sign {
                id,
                text_sha256: sha,
            }),
            (Some(id), None) => {
                return Err(stopped(format!(
                    "approval {id}: the digest of its verified text is not known {step}; nothing is written"
                )));
            }
            (None, _) => None,
        };
        proof::prove(sign, &self.hub.repo, &self.signed_now, step, branch, head)
    }

    /// With `--approval`: each pull request the sign pins, read fresh from GitHub, is open at
    /// exactly its pinned head, or merged into the trunk at exactly its pinned head (then it is
    /// skipped as already landed, nothing signed). Closed, merged at another head or into another
    /// branch, or moved: refused. Read before the spend and again after it; one read of each
    /// pull request each time.
    fn pins_hold(&self, queue: &Queue, id: &str) -> Result<()> {
        for e in &queue.prs {
            let pin = e.head.as_deref().unwrap_or_default();
            let v = self.hub.view(e.number)?;
            let at = |what: &str| {
                anyhow::anyhow!(
                    "approval {id}: {}#{} {what}, and the sign pins {}; nothing was signed",
                    queue.repo,
                    e.number,
                    short(pin)
                )
            };
            if v.merged {
                if v.base != self.trunk {
                    return Err(at(&format!("was merged into {}, not {}", v.base, self.trunk)));
                }
                if v.head != pin {
                    return Err(at(&format!(
                        "was merged at a different head, {}",
                        short(&v.head)
                    )));
                }
            } else if v.state != "open" {
                return Err(at(&format!("is {}, not open", v.state)));
            } else if v.head != pin {
                return Err(at(&format!("pin moved: its head is {} now", short(&v.head))));
            }
        }
        Ok(())
    }

    /// Step 1's judgement of what GitHub says. `Ok(true)`: it already landed on the trunk.
    /// A pull request merged into any other branch has not landed, and stops. An open one must
    /// be landable, and at the head the queue names for it when the queue names one (that head,
    /// or a commit this state directory signed in its place). Under `--approval`, only the
    /// pinned head itself or a commit this run signed in its place: a heads record left by an
    /// earlier run is not this sign's.
    fn admit(&self, o: &Outcome, view: &View) -> std::result::Result<bool, Stop> {
        if view.merged {
            if view.base != self.trunk {
                return Err(stopped(format!(
                    "it was merged into {}, not into {}",
                    view.base, self.trunk
                )));
            }
            return Ok(true);
        }
        self.approved_branch(o, view)?;
        self.landable(view)?;
        if let Some(queued) = &o.queued_head
            && !is_queued_head(&self.ours(), o.number, &view.head, queued)
        {
            return Err(stopped(format!(
                "the head moved since it was queued: it is {} now, and the queue names {}",
                short(&view.head),
                short(queued)
            )));
        }
        Ok(false)
    }

    /// The commits this landing may treat as its own signed replacements of a queued head.
    /// Under `--approval`: those this run signed, and an earlier run's record only where its
    /// signed commit is exactly the head the sign pins for that pull request in this repository,
    /// so a heads record can never make a commit the sign does not pin count as signed.
    /// Otherwise: all this state directory recorded.
    fn ours(&self) -> Vec<Record> {
        if self.under.is_none() {
            return self.records.clone();
        }
        let repo = sign_lock::repo_key(&self.hub.repo);
        let pinned = |r: &Record| {
            self.approval_pins.as_ref().is_some_and(|pins| {
                pins.iter()
                    .any(|p| p.repo == repo && p.pr == Some(r.pr) && p.head == r.signed)
            })
        };
        let mut ours = self.signed_now.clone();
        ours.extend(
            self.records
                .iter()
                .filter(|r| pinned(r) && !self.signed_now.contains(r))
                .cloned(),
        );
        ours
    }

    fn approved_branch(&self, o: &Outcome, view: &View) -> std::result::Result<(), Stop> {
        if let Some(pins) = &self.approval_pins
            && !pins.iter().any(|p| {
                p.repo == sign_lock::repo_key(&self.hub.repo)
                    && p.pr == Some(o.number)
                    && Some(p.head.as_str()) == o.queued_head.as_deref()
                    && p.branch
                        .as_deref()
                        .is_none_or(|b| b == sign_lock::branch_key(&view.branch))
            })
        {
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
        if !self.ours().iter().any(|r| r.pr == n && r.signed == head) {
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
        let ours = self.ours().iter().any(|r| r.pr == n && r.signed == head);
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
        // a sign voided, withdrawn or lapsed since the run began, or a branch or head another
        // live sign pins, costs no signature: the proof the push will need is made now as well,
        // and used up here (the push makes its own, after the signature)
        self.proof("before the signature", &view.branch, head)
            .and_then(|fresh| fresh.spend(&view.branch, head))
            .map_err(|s| acting(s.detail))?;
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
        self.signed_now.push(Record {
            pr: n,
            original: head.to_string(),
            signed: signed.clone(),
        });
        self.note(n, head);
        // the signature may have waited on a person or a key: the whole proof is made again now,
        // right before the push, and the push takes it
        let fresh = self.proof("before the push", &view.branch, head).map_err(|s| {
            acting(format!("{}; the signed commit {} was not pushed", s.detail, short(&signed)))
        })?;
        self.push_signed(fresh, view, head, &signed)?;
        self.audit_after(n, "pushed", head, &signed, &view.branch);
        self.rec.phase(runs::PUSHED);
        eprintln!("{n}: sent {} to {}", short(&signed), view.branch);
        Ok(signed)
    }

    /// THE push of a land: the signed commit to the pull request's branch, with a lease on
    /// `head`. It takes the proof made for that branch at that head, by value.
    fn push_signed(
        &self,
        fresh: proof::Fresh,
        view: &View,
        head: &str,
        signed: &str,
    ) -> std::result::Result<(), Stop> {
        fresh.spend(&view.branch, head).map_err(|s| acting(s.detail))?;
        let args = trunk::commit_push_args(
            "cake land",
            &trunk::Push {
                remote: "origin",
                branch: &view.branch,
                lease: head,
                source: signed,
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
        Ok(())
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
        // Each write to the scratch branch takes a proof made just before it for the scratch
        // branch AT ITS HEAD (read from GitHub, or known: the parent the ref is made at and the
        // commit is made on, then the commit GitHub made), so a live sign that pins the scratch
        // branch by name, or pins that head with its branch unknown, refuses it. A head that
        // cannot be known refuses the write.
        let prove = |step: &str, head: &str| -> Result<proof::Fresh> {
            self.proof(step, &scratch, head)
                .map_err(|s| anyhow::anyhow!(s.detail))
        };
        let write = |fresh: proof::Fresh, head: &str, method: &str, path: String, body: Value| {
            self.hub
                .write(fresh, &scratch, head, method, path, body)
                .map_err(|s| anyhow::anyhow!(s.detail))
        };
        // a scratch branch a killed run left behind is not this run's to build on: it is
        // deleted at the head it is at now
        if let Some(stale) = self.branch_head(&scratch)? {
            let fresh = prove("before deleting a stale scratch branch", &stale)?;
            let _ = write(fresh, &stale, "DELETE", gone.clone(), Value::Null);
        }
        let fresh = prove("before making the scratch branch", parent)?;
        let (st, v) = write(
            fresh,
            parent,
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
        let made = prove("before GitHub makes the commit", parent).and_then(|fresh| {
            self.commit_on_scratch(fresh, &scratch, tree, parent, message, &adds, &dels)
        });
        // the cleanup, at the commit GitHub made, or (none made) at the head read now
        let at = match &made {
            Ok(oid) => Ok(Some(oid.clone())),
            Err(_) => self.branch_head(&scratch),
        };
        let at = match at {
            Ok(Some(at)) => at,
            Ok(None) => return made,
            Err(e) => {
                eprintln!(
                    "{n}: the scratch branch {scratch} was not deleted: its head cannot be read ({e:#}); delete it by hand"
                );
                return Err(made.err().unwrap_or(e).context(format!(
                    "the scratch branch {scratch} was left as it is; nothing was pushed"
                )));
            }
        };
        let fresh = match prove("before deleting the scratch branch", &at) {
            Ok(fresh) => fresh,
            Err(e) => {
                eprintln!("{n}: the scratch branch {scratch} was not deleted ({e:#}); delete it by hand");
                // the first refusal is the one said; a commit made on a branch whose cleanup is
                // refused is not used either
                return Err(made.err().unwrap_or(e).context(format!(
                    "the scratch branch {scratch} was left as it is; nothing was pushed"
                )));
            }
        };
        match write(fresh, &at, "DELETE", gone, Value::Null) {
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

    /// The commit a branch of the repository is at, read from GitHub now
    /// (`GET /repos/{repo}/git/ref/heads/{branch}`); `None` when there is no such branch.
    fn branch_head(&self, branch: &str) -> Result<Option<String>> {
        let path = format!("/repos/{}/git/ref/heads/{branch}", self.hub.repo);
        let (st, v) = self.hub.read(&path)?;
        if st == 404 {
            return Ok(None);
        }
        let sha = v
            .pointer("/object/sha")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if st >= 300 || !trunk::is_commit_id(&sha) {
            bail!("GET {path} -> {st}: {}", said(&v));
        }
        Ok(Some(sha))
    }

    fn commit_on_scratch(
        &self,
        fresh: proof::Fresh,
        scratch: &str,
        tree: &str,
        parent: &str,
        message: &str,
        adds: &[(String, String)],
        dels: &[String],
    ) -> Result<String> {
        // the commit is made on the scratch branch at `parent` (`expectedHeadOid`)
        let (st, v) = self
            .hub
            .write(
                fresh,
                scratch,
                parent,
                "POST",
                "/graphql".to_string(),
                commit_on_branch(&self.hub.repo, scratch, parent, message, adds, dels),
            )
            .map_err(|s| anyhow::anyhow!(s.detail))?;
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

    /// A pull request whose base is not the trunk is pointed at it, under a proof made for its
    /// branch at `head` (the head this run put there, or the pin).
    fn repoint(&self, n: u64, view: &View, head: &str) -> std::result::Result<(), Stop> {
        if view.base == self.trunk {
            return Ok(());
        }
        let fresh = self
            .proof("before pointing it at the trunk", &view.branch, head)
            .map_err(|s| acting(s.detail))?;
        let (st, v) = self
            .hub
            .write(
                fresh,
                &view.branch,
                head,
                "PATCH",
                format!("/repos/{}/pulls/{n}", self.hub.repo),
                json!({ "base": self.trunk }),
            )
            .map_err(|s| acting(s.detail))?;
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
        let mut bell = match crate::doorbell::path()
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
    fn mark_ready(&self, n: u64, view: &View, head: &str) -> std::result::Result<(), Stop> {
        let fresh = self.proof("before marking it ready", &view.branch, head)?;
        let (st, v) = self.hub.write(
            fresh,
            &view.branch,
            head,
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
    fn merge(&self, n: u64, branch: &str, sha: &str) -> std::result::Result<Option<String>, Stop> {
        // a sign voided, withdrawn or lapsed since the run began, or a lock another sign took on
        // the branch or the head, merges nothing more
        let fresh = self.proof("before the merge", branch, sha)?;
        let (st, v) = self.hub.write(
            fresh,
            branch,
            sha,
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
                                self.repoint(n, &view, &s)?;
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
                    self.landed_on_trunk(m, &tip)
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
                s
            }
        };
        o.signed_head = Some(new.clone());
        self.repoint(n, &view, &new)?;
        self.wait_for_checks(n, &new)?;
        let again = self.hub.view(n)?;
        self.approved_branch(o, &again)?;
        if again.draft {
            self.mark_ready(n, &again, &new)?;
            eprintln!("{n}: waiting 15 seconds for GitHub to start the checks of the ready pull request");
            self.sleeper.sleep(15);
            self.wait_for_checks(n, &new)?;
        }
        self.wait_mergeable(n, &new)?;
        // one more reading, for a check that started while GitHub was deciding
        self.wait_for_checks(n, &new)?;
        // the merge goes where the pull request points: read that once more
        let last = self.hub.view(n)?;
        self.approved_branch(o, &last)?;
        if last.base != self.trunk {
            return Err(stopped(format!(
                "its base is {} just before the merge, not {}. It is not merged; the signed commit stays on its branch",
                last.base, self.trunk
            )));
        }
        if let Some(became) = self.merge(n, &last.branch, &new)? {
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
    ] {
        crate::valued(args, f)?;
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
    let one_at_a_time = has("--one-at-a-time");
    let approval = id
        .map(|id| verify_approval(&chitin, id, &queue, one_at_a_time))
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
    let (identity, pins) = approval
        .as_ref()
        .map_or((None, None), |a| (Some(a.identity.clone()), a.pins.clone()));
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
    let records = if heads_file.exists() {
        parse_heads(&std::fs::read_to_string(&heads_file)?)
            .with_context(|| heads_file.display().to_string())?
    } else {
        vec![]
    };
    // Under `--approval` no head read from a file chooses a merge base: neither the heads
    // record's originals nor `--heads-from` (a file any process of this user can write, and
    // GitHub's squash merge leaves no ancestry that could prove such a head landed). Only heads
    // this run read from GitHub (the queue's) or signed stand as bases.
    let heads: Vec<(u64, String)> = if id.is_some() {
        if !script_heads.is_empty() {
            eprintln!(
                "--heads-from is ignored under --approval: only heads this run reads from GitHub or signs choose a base"
            );
        }
        vec![]
    } else {
        let mut heads: Vec<(u64, String)> =
            records.iter().map(|r| (r.pr, r.original.clone())).collect();
        heads.extend(script_heads);
        heads
    };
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
        signed_now: vec![],
        heads,
        sleeper: Sleeper::from_env(),
        lines: !as_json,
        merged_as: BTreeMap::new(),
        rec: rec.clone(),
        under: id.map(str::to_string),
        approval_signer: identity.as_ref().and_then(|a| a.signer.clone()),
        approval_pins: pins,
        approval_sha256: approval.as_ref().map(|a| a.text_sha256.clone()),
        signer,
        viewer,
    };
    // Every pinned pull request, read fresh: open at its pin, or merged at its pin. A dry run
    // makes this check too; it makes every check but the spend.
    if let (Some(id), Some(_)) = (id, &approval) {
        land.pins_hold(&queue, id)?;
    }
    // The last step before the first signature: spend the sign at chitin. Nothing so far signed,
    // pushed or merged, so a refusal before here leaves the sign unspent (chitin's own verify may
    // have marked a lapsed pins record expired); from here on, whatever happens, a land under
    // this sign has begun and a rerun needs a new sign.
    if apply && let (Some(id), Some(verified)) = (id, &approval) {
        let read_back = spend_approval(&chitin, id, &queue, one_at_a_time, verified, rec)?;
        // from here the land goes by the record read back after the spend, not the one before
        land.approval_pins = Some(read_back);
        // and every pin again, read after the spend: what the sign pins still holds
        if let Err(e) = land.pins_hold(&queue, id) {
            settle(&chitin, id, "refused", "a pin no longer held after the spend", rec);
            return Err(e.context(format!(
                "approval {id} was spent at chitin, and this needs a new sign"
            )));
        }
    }
    let prs = match land.go(&queue, apply, one_at_a_time) {
        Ok(prs) => prs,
        Err(e) => {
            if apply && let Some(id) = id {
                settle(&chitin, id, "refused", "cake land stopped with an error", &rec);
            }
            return Err(e);
        }
    };
    let report = Report {
        repo: queue.repo.clone(),
        trunk: trunk_name,
        why: queue.why.clone(),
        apply,
        prs,
        approval: identity,
    };
    // The sign was spent when the land began; its record now says how the land ended, which also
    // lets go of the branch lock. `ran` when anything landed, `refused` when nothing did. Either
    // is final at chitin, and a rerun needs a new sign whatever this mark says.
    if apply && let Some(id) = id {
        if report.prs.iter().any(|o| o.state == LANDED) || report.ok() {
            let why = if !report.prs.iter().any(|o| o.state == LANDED) {
                "cake land: every pull request it pins was already landed at its pin; nothing was done"
            } else if report.ok() {
                "cake land completed"
            } else {
                "cake land stopped after landing part of its queue"
            };
            settle(&chitin, id, "ran", why, &rec);
        } else {
            settle(&chitin, id, "refused", "cake land stopped before landing anything", &rec);
        }
    }
    if as_json {
        crate::out(&format!("{}\n", serde_json::to_value(&report)?));
    } else if !apply {
        // each pull request's line was printed when it was known; the last line of a dry run
        // names the apply command, pinned to the approved or observed heads
        let read: Vec<(u64, String)> = report
            .prs
            .iter()
            .map(|o| {
                (
                    o.number,
                    o.queued_head.clone().unwrap_or_else(|| o.head.clone()),
                )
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
