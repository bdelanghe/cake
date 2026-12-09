//! `cake signed-serve`: send on Bobby's signature. cake never sends on its own; this acts only on a
//! chitin message from `bobby` (signed with his Secure Enclave key, or his passkey on /approve:
//! chitin verifies both before the message reaches the inbox) whose text is exactly
//!
//!     cake serve <owner/repo> <slice> plan <sha256>
//!
//! naming one slice and that slice's plan sha256 (the dry run `serve pr --update --github gh
//! --only <slice>` prints it; `cake signed-orders` lists the lines). For that slice only, and only
//! for a repo in the targets file, it bakes the slice's branch from the pinned wip, pushes it
//! (`pr/*`, `stack/*` or `cake/*`, through the repo's pre-push hook), serves it
//! with `--expect-plan` (so a changed plan is refused, nothing sent) and replies to the sender with the
//! PR link. Every message is answered once and acked; processed ids are kept in the state dir.
//!
//! One order may cover a whole plan instead of one slice (docs/signing.md):
//!
//!     cake serve <owner/repo> all <N> slices plan <sha256>
//!
//! where N is the number of slices and the sha256 is the plan order's hash (`plan_order_hash`):
//! over the whole-plan request hash and, per slice, its branch, the commit origin holds for that
//! branch, the commit `cake bake` makes for it, and the slice's own request hash. It is refused,
//! nothing sent, unless N is the plan's slice count, every slice can be served, and the hash
//! recomputed here is the signed one. Then every slice is carried out in plan order by the
//! per-slice steps above, each held to the values that were hashed (the kept request hash is its
//! `--expect-plan`, the kept commit is what is pushed, the kept origin commit is the push's
//! lease), stopping at the first that fails.
//!
//! A top-level `senders = [...]` in the targets file widens who may order (default `["bobby"]`):
//! serving only opens a PR, which is easy to pull back, and merging still needs Bobby's approval.
//!
//! The inbox is chitin's (`chitin inbox serve --as <title>` keeps it; `chitin inbox --json` reads it).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
pub struct Target {
    /// `owner/name` on GitHub
    pub repo: String,
    /// a clone of it, with the wip commit present
    pub clone: PathBuf,
    /// the plan (a cut file)
    pub plan: PathBuf,
    /// the wip commit the plan was iced on (pinned: a later wip push changes nothing here)
    pub wip: String,
    /// each slice's intent from the cycles (`serve pr --intents`); absent = the wip's records alone.
    /// An order's hash covers the text rendered from it, so a changed map refuses the order.
    pub intents: Option<PathBuf>,
}

impl Target {
    /// The `serve pr` arguments every dry run and send of this target shares, so what is hashed
    /// and what is sent are rendered from the same inputs.
    fn serve_args(&self, repo: &str) -> Vec<String> {
        let mut a: Vec<String> = ["serve", "pr", "--github-repo", repo, "--update"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        a.extend(["--github".into(), "gh".into()]);
        a.extend(["--plan".into(), self.plan.to_string_lossy().to_string()]);
        a.extend(["--wip".into(), self.wip.clone()]);
        if let Some(m) = &self.intents {
            a.extend(["--intents".into(), m.to_string_lossy().to_string()]);
        }
        a
    }
}

#[derive(Debug, Deserialize)]
pub struct Targets {
    #[serde(rename = "target", default)]
    pub targets: Vec<Target>,
    /// the chitin seats whose order moves a slice (default: bobby alone). Bobby, 2026-11-12: "for cake I
    /// don't want to sign everything in chitin it's easy to pull these prs back if we don't like them so we
    /// should iterate": a served PR is only opened, never merged (merging stays on his own signature, which `cake land` asks for),
    /// so a fleet seat he names here may order one. The plan sha check is unchanged for every sender.
    #[serde(default = "default_senders")]
    pub senders: Vec<String>,
}

fn default_senders() -> Vec<String> {
    vec!["bobby".to_string()]
}

/// One approval: what bobby signed. Either one slice, or every slice of one plan.
#[derive(Debug, PartialEq)]
pub enum Order {
    /// `cake serve <repo> <slice> plan <sha256>`: one slice; the hash is that slice's dry run's.
    Slice {
        repo: String,
        slice: String,
        plan_sha256: String,
    },
    /// `cake serve <repo> all <N> slices plan <sha256>`: all N slices of the plan; the hash is
    /// the plan order's (`plan_order_hash`).
    Plan {
        repo: String,
        slices: usize,
        plan_sha256: String,
    },
}

impl Order {
    pub fn repo(&self) -> &str {
        match self {
            Order::Slice { repo, .. } | Order::Plan { repo, .. } => repo,
        }
    }
}

/// What to send back for a text that is not an order.
const NOT_AN_ORDER: &str = "not an order: send exactly `cake serve <owner/repo> <slice> plan <sha256>` or `cake serve <owner/repo> all <N> slices plan <sha256>`; nothing was sent";

fn is_repo(s: &str) -> bool {
    s.split('/').count() == 2
}

/// 64 lowercase hex digits.
fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A decimal count of at least 1 with no leading zero (so `0`, `02` and `+2` are not counts).
fn count(s: &str) -> Option<usize> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The order in `text`, or `None` when it is not exactly `cake serve <repo> <slice> plan <sha256>`
/// or `cake serve <repo> all <N> slices plan <sha256>`. The forms are told apart by their word
/// count (six and eight), so a slice named `all` is still a slice order in the six-word form.
pub fn parse(text: &str) -> Option<Order> {
    let w: Vec<&str> = text.split_whitespace().collect();
    match w.as_slice() {
        ["cake", "serve", repo, slice, "plan", sha] if is_repo(repo) && is_sha256(sha) => {
            Some(Order::Slice {
                repo: repo.to_string(),
                slice: slice.to_string(),
                plan_sha256: sha.to_string(),
            })
        }
        ["cake", "serve", repo, "all", n, "slices", "plan", sha]
            if is_repo(repo) && is_sha256(sha) =>
        {
            count(n).map(|slices| Order::Plan {
                repo: repo.to_string(),
                slices,
                plan_sha256: sha.to_string(),
            })
        }
        _ => None,
    }
}

/// A command that ran and failed: `what` is its command line, `why` what it printed. Shown as
/// `<what>: <why>`; a plan order's reply puts `why` first (`reason_first`), since a reply is cut.
#[derive(Debug)]
struct Failed {
    what: String,
    why: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.what, self.why)
    }
}

impl std::error::Error for Failed {}

/// Why `e` happened, before the command line it came from when it is a failed command.
fn reason_first(e: &anyhow::Error) -> String {
    match e.downcast_ref::<Failed>() {
        Some(f) => format!("{} (from `{}`)", f.why, f.what),
        None => format!("{e:#}"),
    }
}

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(prog)
        .current_dir(dir)
        .args(args)
        .output()
        .with_context(|| format!("run {prog}"))?;
    if !o.status.success() {
        return Err(anyhow::Error::new(Failed {
            what: format!("{prog} {}", args.join(" ")),
            why: format!(
                "{}{}",
                String::from_utf8_lossy(&o.stderr).trim(),
                String::from_utf8_lossy(&o.stdout).trim()
            ),
        }));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The plan's base must resolve to a commit in the serving clone: a base such as `gh/main` that
/// exists only in the clone the plan was cut in makes every `serve pr` here fail late, after
/// someone has signed. Checked when orders are listed and again before anything is carried out.
pub fn check_base(t: &Target) -> Result<()> {
    let cut = cake_core::cut::Cut::parse(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let base = cut.meta.base.as_deref().unwrap_or("main");
    let spec = format!("{base}^{{commit}}");
    run(&t.clone, "git", &["rev-parse", "--verify", "-q", &spec]).map_err(|_| {
        anyhow::anyhow!(
            "the plan's base `{base}` does not resolve in the serving clone {}: fetch or create that ref there, or cut the plan on a base that exists there",
            t.clone.display()
        )
    })?;
    Ok(())
}

/// The sha256 `signed-serve` will check for `slice` of `t`'s plan: the plan hash of the dry run
/// `serve pr --update --github gh --only <slice>`, which differs per slice and from the whole-plan
/// dry run. Reads GitHub (gets only), sends nothing.
pub fn slice_plan_hash(cake: &str, t: &Target, repo: &str, slice: &str) -> Result<String> {
    plan_hash(cake, t, repo, Some(slice))
}

/// The plan hash of the dry run `serve pr --update --github gh [--only <slice>]` in `t`'s clone:
/// one slice's requests with `only`, every request the whole plan would send without it. Reads
/// GitHub (gets only), sends nothing.
fn plan_hash(cake: &str, t: &Target, repo: &str, only: Option<&str>) -> Result<String> {
    check_base(t)?;
    let shared = t.serve_args(repo);
    let mut a: Vec<&str> = shared.iter().map(String::as_str).collect();
    if let Some(slice) = only {
        a.extend(["--only", slice]);
    }
    a.extend(["--dry-run", "--json"]);
    let v: Value = serde_json::from_str(&run(&t.clone, cake, &a)?)?;
    v["plan_sha256"].as_str().map(String::from).ok_or_else(|| {
        anyhow::anyhow!(
            "{}: the dry run printed no plan sha256",
            only.unwrap_or("the whole plan")
        )
    })
}

/// The whole-plan dry run's request hash, with its stack requests: the ones that take a stack apart
/// and the ones that make or extend one. A request's slice is `None` only for a stack request. Read
/// from one dry run, so the hash covers exactly the requests returned; sends nothing.
fn whole_plan(cake: &str, t: &Target, repo: &str) -> Result<(String, StackRequests)> {
    check_base(t)?;
    let shared = t.serve_args(repo);
    let mut a: Vec<&str> = shared.iter().map(String::as_str).collect();
    a.extend(["--dry-run", "--json"]);
    let v: Value = serde_json::from_str(&run(&t.clone, cake, &a)?)?;
    let sha = v["plan_sha256"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the whole plan: the dry run printed no plan sha256"))?;
    let mut stacks = StackRequests::default();
    for r in v["requests"].as_array().into_iter().flatten() {
        if !r["slice"].is_null() {
            continue;
        }
        let req = cake_gh::Request {
            method: r["method"].as_str().unwrap_or("").to_string(),
            path: r["path"].as_str().unwrap_or("").to_string(),
            body: r["body"].clone(),
            slice: None,
        };
        let at = format!("/repos/{repo}/stacks");
        let rest = req.path.strip_prefix(&at).filter(|_| req.method == "POST");
        match rest {
            Some(p) if p.ends_with("/unstack") => stacks.apart.push(req),
            Some(p) if p.is_empty() || p.ends_with("/add") => stacks.made.push(req),
            _ => bail!(
                "{} {}: a request of no slice that is not a stack request, so there is no plan order",
                req.method,
                req.path
            ),
        }
    }
    // every stack taken apart is shown with its members, and one holding a pull request that no
    // slice of the plan serves is refused: the signature would pull it out of its stack unseen
    let nums = |x: &Value| -> Vec<u64> {
        x.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect()
    };
    for r in &stacks.apart {
        let n: u64 = r
            .path
            .rsplit('/')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let Some(info) = v["stacks_apart"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["stack"].as_u64() == Some(n))
        else {
            bail!("stack #{n} is taken apart but the dry run did not say which pull requests are in it, so there is no plan order");
        };
        let (members, outside) = (nums(&info["members"]), nums(&info["outside"]));
        if !outside.is_empty() {
            let list = |v: &[u64]| v.iter().map(|m| format!("#{m}")).collect::<Vec<_>>().join(", ");
            bail!(
                "stack #{n} ({}) would be taken apart, and {} not in this plan would leave it: no plan order",
                list(&members),
                list(&outside)
            );
        }
        stacks.members.push((n, members));
    }
    Ok((sha.to_string(), stacks))
}

/// A plan order's stack requests, exactly as its whole-plan request hash covers them.
#[derive(Debug, Default)]
pub struct StackRequests {
    /// sent before the first slice: GitHub refuses a base change on a stacked pull request
    pub apart: Vec<cake_gh::Request>,
    /// sent after the last slice, once every pull request has a number
    pub made: Vec<cake_gh::Request>,
    /// each stack taken apart and the pull requests in it, all of them the plan's (see `whole_plan`)
    pub members: Vec<(u64, Vec<u64>)>,
}

impl StackRequests {
    /// What the signature does to stacks, for the signer.
    fn effect(&self) -> String {
        let number = |r: &cake_gh::Request| {
            let mut p = r.path.rsplit('/');
            p.next();
            format!("#{}", p.next().unwrap_or(""))
        };
        let mut does: Vec<String> = self
            .apart
            .iter()
            .map(|r| {
                let n = number(r);
                let held = self
                    .members
                    .iter()
                    .find(|(s, _)| format!("#{s}") == n)
                    .map(|(_, m)| {
                        m.iter().map(|x| format!("#{x}")).collect::<Vec<_>>().join(" ")
                    })
                    .unwrap_or_default();
                format!("takes stack {n} (holding {held}) apart before the first slice")
            })
            .collect();
        for r in &self.made {
            let n = r.body["pull_requests"].as_array().map_or(0, Vec::len);
            does.push(if r.path.ends_with("/add") {
                format!("adds {n} pull requests to stack {} after the last slice", number(r))
            } else {
                format!("makes a stack of {n} pull requests after the last slice")
            });
        }
        if does.is_empty() {
            "changes no stack".into()
        } else {
            does.join(", ")
        }
    }
}

/// Only these branch names are ever pushed.
fn is_slice_branch(branch: &str) -> bool {
    branch.starts_with("pr/") || branch.starts_with("stack/") || branch.starts_with("cake/")
}

/// One slice of a plan order: everything about it that the order's hash covers. Computed once,
/// before anything is sent, and then held to: nothing here is computed again for the send.
#[derive(Debug)]
pub struct Branch {
    pub slice: String,
    /// the branch `cake bake` names for the slice
    pub branch: String,
    /// the commit `cake bake` makes for it from the pinned wip
    pub commit: String,
    /// the commit origin holds for that branch (`git ls-remote origin`), `None` when it has none
    pub was: Option<String>,
    /// the slice's own request hash (`slice_plan_hash`): its `--expect-plan` when it is sent
    pub requests_sha256: String,
}

/// What one plan order covers: every slice, in plan order, the whole-plan request hash, and the
/// order's hash over all of it (`plan_order_hash`), which is what is signed.
#[derive(Debug)]
pub struct PlanScope {
    pub branches: Vec<Branch>,
    pub requests_sha256: String,
    pub stacks: StackRequests,
    pub order_sha256: String,
}

/// The first line of a plan order's canonical text: the format's name and version. v2: the plan's
/// stack requests are sent (v1 hashed them and sent none), so no order signed as v1 matches.
pub const PLAN_ORDER_FORMAT: &str = "cake plan order v2";

/// The canonical text a plan order's hash is taken over (docs/signing.md): the format line, the
/// whole-plan request hash, then one line per slice in plan order,
/// `<slice id> <branch> <commit on origin, or none> <baked commit> <slice request hash>`,
/// every line ending in a newline. No field holds whitespace (`plan_scope` refuses one that does).
pub fn plan_order_text(requests_sha256: &str, branches: &[Branch]) -> String {
    let mut text = format!("{PLAN_ORDER_FORMAT}\n{requests_sha256}\n");
    for b in branches {
        text.push_str(&format!(
            "{} {} {} {} {}\n",
            b.slice,
            b.branch,
            b.was.as_deref().unwrap_or("none"),
            b.commit,
            b.requests_sha256
        ));
    }
    text
}

/// The sha256 a plan order names: of `plan_order_text`. The one place it is computed, for
/// `signed-orders --plan-order` and for `signed-serve` alike (both through `plan_scope`).
pub fn plan_order_hash(requests_sha256: &str, branches: &[Branch]) -> String {
    cake_core::pins::sha256(&plan_order_text(requests_sha256, branches))
}

/// One field of the canonical text: not empty, no whitespace.
fn one_word(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_whitespace)
}

/// The commit origin holds for `branch`, asked of origin itself (`git ls-remote origin` in the
/// target's clone: the call the push's lease is read by), or `None` when origin has no such
/// branch. An origin that cannot be read is an error, never "none".
fn remote_head(t: &Target, branch: &str) -> Result<Option<String>> {
    let name = format!("refs/heads/{branch}");
    let out = run(&t.clone, "git", &["ls-remote", "origin", &name])?;
    Ok(out.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        match (w.next(), w.next()) {
            (Some(id), Some(r)) if r == name => Some(id.to_string()),
            _ => None,
        }
    }))
}

/// What a plan order for `t` covers, or why there is none: the plan's base resolves here, the
/// plan has a slice, every slice can be served on its own (the per-slice dry run `signed-orders`
/// lists it by), and every slice bakes to a branch that may be pushed. Reads GitHub (gets only),
/// reads origin (`git ls-remote`) and bakes dry (commits in the object store, no ref written);
/// sends nothing.
pub fn plan_scope(cake: &str, t: &Target, repo: &str) -> Result<PlanScope> {
    check_base(t)?;
    let cut = cake_core::cut::Cut::parse(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    if cut.slices.is_empty() {
        bail!("the plan has no slices, so there is no plan order");
    }
    // every slice's own request hash, kept: it is that slice's `--expect-plan` when it is sent
    let mut own: Vec<String> = vec![];
    let mut unservable: Vec<String> = vec![];
    for s in &cut.slices {
        match slice_plan_hash(cake, t, repo, &s.id) {
            Ok(h) => own.push(h),
            Err(e) => unservable.push(format!("{}: {e:#}", s.id)),
        }
    }
    if !unservable.is_empty() {
        bail!(
            "{} of {} slices cannot be served, so there is no plan order: {}",
            unservable.len(),
            cut.slices.len(),
            unservable.join("; ")
        );
    }
    let plan = t.plan.to_string_lossy().to_string();
    let baked: Value = serde_json::from_str(&run(
        &t.clone,
        cake,
        &[
            "bake",
            "--plan",
            plan.as_str(),
            "--wip",
            t.wip.as_str(),
            "--json",
        ],
    )?)?;
    let mut branches: Vec<Branch> = vec![];
    for (s, requests_sha256) in cut.slices.iter().zip(own) {
        let b = baked["branches"]
            .as_array()
            .and_then(|l| l.iter().find(|b| b["slice"] == s.id.as_str()))
            .ok_or_else(|| anyhow::anyhow!("{}: bake made no branch", s.id))?;
        let branch = b["branch"].as_str().unwrap_or("").to_string();
        if !is_slice_branch(&branch) {
            bail!(
                "{}: its branch `{branch}` is not a slice branch (pr/*, stack/*, cake/*) and would not be pushed, so there is no plan order",
                s.id
            );
        }
        let commit = b["commit"].as_str().unwrap_or("").to_string();
        if !one_word(&s.id) || !one_word(&branch) || !one_word(&commit) {
            bail!(
                "{}: its id, its branch `{branch}` or its baked commit `{commit}` is empty or holds whitespace, so it cannot be named in a plan order",
                s.id
            );
        }
        // what origin holds for the branch now: listed for the signer, hashed, and the lease
        let was = remote_head(t, &branch)
            .with_context(|| format!("{}: read origin for its branch {branch}", s.id))?;
        branches.push(Branch {
            slice: s.id.clone(),
            branch,
            commit,
            was,
            requests_sha256,
        });
    }
    let (requests_sha256, stacks) = whole_plan(cake, t, repo)?;
    let order_sha256 = plan_order_hash(&requests_sha256, &branches);
    Ok(PlanScope {
        branches,
        requests_sha256,
        stacks,
        order_sha256,
    })
}

/// What pushing a baked branch does to origin, from what origin itself answered (`remote_head`):
/// the same value the order's hash covers and the push's lease expects.
enum Push {
    New,
    Unchanged,
    Replaced,
}

fn push_of(b: &Branch) -> Push {
    match b.was.as_deref() {
        None => Push::New,
        Some(c) if c == b.commit => Push::Unchanged,
        Some(_) => Push::Replaced,
    }
}

/// One line of a `#` comment: never an order, whatever the text holds.
fn comment(text: &str) -> String {
    format!("# {}", text.replace(['\n', '\r'], " "))
}

/// `signed-orders --plan-order`: for every target (or `only_repo`), the one line that orders the
/// whole plan, after `#` lines listing what that signature causes: each slice's branch, the
/// commit origin holds for it now (or `none`) and the commit it is pushed as, then what the
/// signature can and cannot do and what voids it, then the whole-plan request hash. A plan with
/// any slice that cannot be served, or an origin that cannot be read, gets a `#` line saying why
/// and no order, and the `bool` is false.
pub fn plan_orders(
    cake: &str,
    targets: &Targets,
    only_repo: Option<&str>,
) -> Result<(Vec<String>, bool)> {
    let mut lines = vec![];
    let mut all = true;
    for t in targets
        .targets
        .iter()
        .filter(|t| only_repo.is_none_or(|r| t.repo == r))
    {
        let scope = match plan_scope(cake, t, &t.repo) {
            Ok(scope) => scope,
            Err(e) => {
                lines.push(comment(&format!("{}: {e:#}", t.repo)));
                all = false;
                continue;
            }
        };
        let n = scope.branches.len();
        lines.push(comment(&format!(
            "{}: one signature serves all {n} slices of {} from wip {}, in this order (origin was read just now, by git ls-remote in {}):",
            t.repo,
            t.plan.display(),
            t.wip,
            t.clone.display()
        )));
        let (mut new, mut unchanged, mut replaced) = (0usize, 0usize, 0usize);
        for b in &scope.branches {
            let state = match push_of(b) {
                Push::New => {
                    new += 1;
                    "created"
                }
                Push::Unchanged => {
                    unchanged += 1;
                    "unchanged"
                }
                Push::Replaced => {
                    replaced += 1;
                    "force-pushed, replacing what origin has"
                }
            };
            lines.push(comment(&format!(
                "{} {}: branch {}, origin has {}, pushed as {}: {state}",
                t.repo,
                b.slice,
                b.branch,
                b.was.as_deref().unwrap_or("none"),
                b.commit
            )));
        }
        lines.push(comment(&format!(
            "{}: this one signature force-pushes {n} branches to origin of {} ({new} created, {unchanged} unchanged, {replaced} replaced) and, for each of the {n} slices, may create its pull request or change that pull request's title, body and base, flip it between draft and ready, and add or remove its reviewers, assignees and labels; it {}; it cannot close, merge or delete a pull request or a branch; it is refused, with nothing sent, if the wip pin, the plan, any commit listed above (on origin or pushed) or any request has changed when it is carried out",
            t.repo,
            t.clone.display(),
            scope.stacks.effect()
        )));
        lines.push(comment(&format!(
            "{}: the sha256 below is of the text `{PLAN_ORDER_FORMAT}`, the whole-plan request hash {}, and one line per slice (docs/signing.md)",
            t.repo, scope.requests_sha256
        )));
        lines.push(format!(
            "cake serve {} all {n} slices plan {}",
            t.repo, scope.order_sha256
        ));
    }
    Ok((lines, all))
}

/// The lines to queue for Bobby's signature, one per slice of every target (or of `only_repo`):
/// exactly what `signed-serve` will accept, hash included. A slice that cannot be served (no
/// changes, a plan base that does not resolve here, ...) is a `# ` comment line saying why, and
/// the `bool` is false: do not queue what is not listed.
pub fn orders(
    cake: &str,
    targets: &Targets,
    only_repo: Option<&str>,
    only_slice: Option<&str>,
) -> Result<(Vec<String>, bool)> {
    let mut lines = vec![];
    let mut all = true;
    for t in targets
        .targets
        .iter()
        .filter(|t| only_repo.is_none_or(|r| t.repo == r))
    {
        let cut = cake_core::cut::Cut::parse(&std::fs::read_to_string(&t.plan)?)
            .with_context(|| format!("read plan {}", t.plan.display()))?;
        if let Err(e) = check_base(t) {
            lines.push(format!("# {}: {e:#}", t.repo));
            all = false;
            continue;
        }
        for s in cut
            .slices
            .iter()
            .filter(|s| only_slice.is_none_or(|x| s.id == x))
        {
            match slice_plan_hash(cake, t, &t.repo, &s.id) {
                Ok(h) => lines.push(format!("cake serve {} {} plan {h}", t.repo, s.id)),
                Err(e) => {
                    lines.push(format!("# {} {}: {e:#}", t.repo, s.id));
                    all = false;
                }
            }
        }
    }
    Ok((lines, all))
}

/// Carry out a one-slice order; the reply text (a PR link, or why nothing was sent).
fn carry_out_slice(
    cake: &str,
    t: &Target,
    repo: &str,
    slice: &str,
    signed: &str,
) -> Result<String> {
    // is it still the approved plan? Compute the hash here (a dry run: reads GitHub, sends
    // nothing) so a refusal can say which hash was computed and which was signed.
    let computed = slice_plan_hash(cake, t, repo, slice)?;
    if computed != signed {
        bail!(
            "the plan changed since it was approved, or the signed hash is not this slice's: signed {signed}, signed-serve computed {computed} for {repo} {slice}; nothing was sent (`cake signed-orders` prints the lines to sign)"
        );
    }
    let mut pushed = false;
    // the trunk as GitHub names it now, read before anything is sent: unread, nothing is
    let default = cake_gh::client::default_branch("gh", repo)?;
    let prs = send_slice(cake, t, repo, slice, signed, None, &default, &mut pushed)?;
    Ok(if prs.is_empty() {
        format!("{slice}: served; GitHub already matched the plan (plan sha256 {computed})")
    } else {
        format!(
            "{slice}: served {} (plan sha256 {computed})",
            prs.join(" ")
        )
    })
}

/// Carry out a whole-plan order; the reply lines. An `Err` is a refusal before anything was
/// sent. Once sending starts, the lines say which slices were served, with their PR links, and
/// which were not: the first slice that fails stops the rest.
fn carry_out_plan(
    cake: &str,
    t: &Target,
    repo: &str,
    slices: usize,
    signed: &str,
) -> Result<Vec<String>> {
    // 1. is it the approved plan, all of it? The count and the order's hash are computed here
    // (dry runs, a dry bake and ls-remote: read GitHub and origin, send nothing) so a refusal
    // can say both sides. Everything the hash covers is kept in `scope` for step 2.
    let scope = plan_scope(cake, t, repo)?;
    if scope.branches.len() != slices {
        bail!(
            "the order names {slices} slices and the plan has {}: signed {slices}, signed-serve counted {} for {repo}; nothing was sent (`cake signed-orders --plan-order` prints the line to sign)",
            scope.branches.len(),
            scope.branches.len()
        );
    }
    if scope.order_sha256 != signed {
        bail!(
            "the plan, its baked commits, origin's branches or GitHub changed since it was approved, or the signed hash is not this plan's: signed {signed}, signed-serve computed {} for {repo} all {slices} slices; nothing was sent (`cake signed-orders --plan-order` prints the line to sign)",
            scope.order_sha256
        );
    }
    // 2. every slice in plan order, each by the one-slice steps, held to what was hashed in
    // step 1: the kept request hash is its `--expect-plan` (never one computed again here), the
    // kept commit is what must bake now and what is pushed, the kept origin commit is the lease
    // the trunk as GitHub names it now, read once BEFORE any stack is taken apart: a failed read
    // is an `Err` (nothing was sent), never a stack left apart with nothing pushed
    let default = cake_gh::client::default_branch("gh", repo)?;
    let mut served: Vec<String> = vec![];
    let mut failed: Option<String> = None;
    let mut numbers: Vec<(String, u64)> = vec![];
    // the kept stack requests, never ones computed again: apart first, made once every slice is served
    for (i, r) in scope.stacks.apart.iter().enumerate() {
        if let Err(e) = cake_gh::client::run_plan("gh", std::slice::from_ref(r)) {
            let why: String = reason_first(&e).chars().take(300).collect();
            // not an `Err`: that reads as "nothing was sent"
            return Ok(vec![format!(
                "{repo}: stopped: 0 of {slices} slices served (plan sha256 {signed}): a stack did not come apart ({i} of {} did before it): {why}; no branch was pushed and no pull request was changed",
                scope.stacks.apart.len()
            )]);
        }
    }
    for b in &scope.branches {
        let mut pushed = false;
        match send_slice(
            cake,
            t,
            repo,
            &b.slice,
            &b.requests_sha256,
            Some(b),
            &default,
            &mut pushed,
        ) {
            Ok(prs) if prs.is_empty() => served.push(format!(
                "{}: served; GitHub already matched the plan",
                b.slice
            )),
            Ok(prs) => {
                let n = prs.last().and_then(|l| l.rsplit('/').next()?.parse().ok());
                numbers.extend(n.map(|n| (b.slice.clone(), n)));
                served.push(format!("{}: served {}", b.slice, prs.join(" ")));
            }
            Err(e) => {
                // the reason first: a reply is cut, and a failed command's line is long
                let why: String = reason_first(&e).chars().take(300).collect();
                let branch = if pushed {
                    format!(
                        "its branch {} was already pushed (origin now has {}) and its pull request was not confirmed",
                        b.branch, b.commit
                    )
                } else {
                    format!("its branch {} was not pushed", b.branch)
                };
                failed = Some(format!(
                    "{}: failed: {why}; {branch}; the slices after it were not tried",
                    b.slice
                ));
                break;
            }
        }
    }
    let done = served.len();
    let mut lines = vec![match &failed {
        None => format!("{repo}: all {slices} slices served (plan sha256 {signed})"),
        Some(_) => format!(
            "{repo}: stopped: {done} of {slices} slices served (plan sha256 {signed})"
        ),
    }];
    lines.extend(served);
    if let Some(f) = failed {
        lines.push(f);
        let rest: Vec<&str> = scope
            .branches
            .iter()
            .skip(done + 1)
            .map(|b| b.slice.as_str())
            .collect();
        if !rest.is_empty() {
            lines.push(format!("not sent: {}", rest.join(", ")));
        }
        if !scope.stacks.apart.is_empty() {
            lines.push("stack: taken apart and not made again; a new order makes it".into());
        }
        return Ok(lines);
    }
    for r in &scope.stacks.made {
        let mut r = r.clone();
        let sent = cake_gh::substitute(&mut r.body, &numbers)
            .and_then(|()| cake_gh::client::run_plan("gh", std::slice::from_ref(&r)));
        lines.push(match sent {
            Ok(_) => "stack: made".into(),
            Err(e) => {
                let why: String = reason_first(&e).chars().take(300).collect();
                format!("stack: failed: {why}; every slice above was served; a new order makes it")
            }
        });
    }
    Ok(lines)
}

/// The one-slice steps: bake the slice's branch from the pinned wip, push it (slice branches
/// only), serve it with `--expect-plan <expect>`. The links of the PRs it made or changed.
///
/// `kept` is the slice as a plan order hashed it (`None` for a one-slice order, whose steps are
/// as they always were). With it, nothing is pushed unless bake now makes the kept branch at the
/// kept commit; that commit itself is what is pushed, not whatever the local branch holds; and
/// the push's lease expects the kept origin commit (no branch, when there was none), so a branch
/// that moved on origin after the order was listed is refused, not overwritten.
///
/// `pushed` is set once the push has succeeded, so a failure can say which side of it it is on.
fn send_slice(
    cake: &str,
    t: &Target,
    repo: &str,
    slice: &str,
    expect: &str,
    kept: Option<&Branch>,
    default: &str,
    pushed: &mut bool,
) -> Result<Vec<String>> {
    let plan =t.plan.to_string_lossy().to_string();
    let common = |verb: &[&str]| -> Vec<String> {
        verb.iter()
            .map(|s| s.to_string())
            .chain(
                ["--plan", &plan, "--wip", &t.wip, "--only", slice, "--json"]
                    .iter()
                    .map(|s| s.to_string()),
            )
            .collect()
    };
    fn args(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }
    let mut serve = t.serve_args(repo);
    serve.extend(["--only", slice, "--json"].map(String::from));
    // 1. the slice's branch, baked from the pinned wip, pushed (pr/*, stack/*, cake/* only); with
    // no kept order the lease is what origin held before the bake, so a push made while it builds
    // is not overwritten (and never a trunk: see the guard below)
    let leases = crate::watch::slice_heads(&t.clone)?;
    let baked: Value =
        serde_json::from_str(&run(&t.clone, cake, &args(&common(&["bake", "--apply"])))?)?;
    let b = baked["branches"]
        .as_array()
        .and_then(|l| l.iter().find(|b| b["slice"] == slice))
        .ok_or_else(|| anyhow::anyhow!("{slice}: bake made no branch"))?;
    let branch = b["branch"].as_str().unwrap_or("");
    if !is_slice_branch(branch) {
        bail!("{branch}: not a slice branch (pr/*, stack/*, cake/*); not pushed");
    }
    let commit = b["commit"].as_str().unwrap_or("");
    // what the push expects origin to hold, and what it pushes
    let (lease, source): (String, String) = match kept {
        Some(k) => {
            if k.branch != branch || k.commit != commit {
                bail!(
                    "bake now makes {branch} at {commit}, and the order was checked for {} at {}: the plan, the wip or the plan's base changed after the order was checked; not pushed",
                    k.branch,
                    k.commit
                );
            }
            (k.was.clone().unwrap_or_default(), k.commit.clone())
        }
        None => {
            (
                leases.get(branch).cloned().unwrap_or_default(),
                format!("refs/heads/{branch}"),
            )
        }
    };
    let cut = cake_core::cut::Cut::parse(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let push = cake_core::trunk::push_args(
        "signed-serve",
        &cake_core::trunk::Push {
            remote: "origin",
            branch,
            lease: &lease,
            source: &source,
        },
        // the trunk as GitHub names it now (through gh, as the serve below): unread, not pushed
        &cake_core::trunk::trunks(
            &t.clone,
            "origin",
            cut.trunk(),
            default,
        )?,
    )?;
    run(
        &t.clone,
        "git",
        &push.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    *pushed = true;
    // 2. serve exactly the plan that was checked
    let mut send = serve;
    send.extend(["--expect-plan", expect].map(String::from));
    let out: Value = serde_json::from_str(&run(&t.clone, cake, &args(&send))?)?;
    let mut prs: Vec<String> = out["served"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["pr"].as_u64())
        .map(|n| format!("https://github.com/{repo}/pull/{n}"))
        .collect();
    prs.dedup();
    Ok(prs)
}

/// The replies as chitin messages of at most `max` characters each: whole lines are kept
/// together while they fit, and a line longer than `max` is cut to it.
fn pack(lines: &[String], max: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in lines {
        let l: String = l.chars().take(max).collect();
        let fits = out
            .last()
            .is_some_and(|m| m.chars().count() + 1 + l.chars().count() <= max);
        if fits {
            if let Some(m) = out.last_mut() {
                m.push('\n');
                m.push_str(&l);
            }
        } else {
            out.push(l);
        }
    }
    out
}

/// Read the inbox once and act on every new message. `state` holds the ids already answered.
pub fn serve_once(
    cake: &str,
    chitin: &str,
    title: &str,
    targets: &Targets,
    state: &Path,
) -> Result<()> {
    std::fs::create_dir_all(state)?;
    let done_path = state.join("done");
    let done = std::fs::read_to_string(&done_path).unwrap_or_default();
    let raw = run(state, chitin, &["inbox", "--as", title, "--json"])?;
    let msgs: Vec<Value> = match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Array(a)) => a,
        _ => raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect(),
    };
    for m in msgs {
        let id = m["msg_id"].as_str().unwrap_or("").to_string();
        if id.is_empty() || done.lines().any(|l| l == id) {
            continue;
        }
        let from = m["from"].as_str().unwrap_or("");
        let text = m["text"].as_str().unwrap_or("");
        // only a listed sender's word moves anything (bobby by default); every message is still answered once
        // (the same rule for both forms of order); a one-slice reply is one line, a plan's is one per slice
        let replies: Vec<String> = if !targets.senders.iter().any(|s| s == from) {
            vec![]
        } else {
            match parse(text) {
                None => vec![NOT_AN_ORDER.to_string()],
                Some(o) => match targets.targets.iter().find(|t| t.repo == o.repo()) {
                    None => vec![format!(
                        "{}: not a cake-serve target; nothing was sent",
                        o.repo()
                    )],
                    Some(t) => match &o {
                        Order::Slice {
                            repo,
                            slice,
                            plan_sha256,
                        } => vec![
                            carry_out_slice(cake, t, repo, slice, plan_sha256)
                                .unwrap_or_else(|e| format!("{slice}: nothing was sent: {e:#}")),
                        ],
                        Order::Plan {
                            repo,
                            slices,
                            plan_sha256,
                        } => carry_out_plan(cake, t, repo, *slices, plan_sha256)
                            .unwrap_or_else(|e| vec![format!("{repo}: nothing was sent: {e:#}")]),
                    },
                },
            }
        };
        for r in pack(&replies, 780) {
            run(state, chitin, &["say", "--as", title, from, &r])?;
        }
        let _ = run(state, chitin, &["ack", &id, "done"]);
        std::fs::write(&done_path, format!("{done}{id}\n"))?;
        return serve_once(cake, chitin, title, targets, state);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha() -> String {
        "a".repeat(64)
    }

    #[test]
    fn both_forms_parse() {
        let sha = sha();
        assert_eq!(
            parse(&format!("cake serve o/r pr/1 plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "pr/1".into(),
                plan_sha256: sha.clone(),
            })
        );
        assert_eq!(
            parse(&format!("cake serve o/r all 13 slices plan {sha}")),
            Some(Order::Plan {
                repo: "o/r".into(),
                slices: 13,
                plan_sha256: sha.clone(),
            })
        );
    }

    #[test]
    fn a_slice_named_all_is_still_a_slice_order() {
        let sha = sha();
        assert_eq!(
            parse(&format!("cake serve o/r all plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "all".into(),
                plan_sha256: sha.clone(),
            })
        );
    }

    #[test]
    fn a_malformed_plan_order_is_not_an_order() {
        let sha = sha();
        for text in [
            format!("cake serve o/r all 02 slices plan {sha}"),
            format!("cake serve o/r all 0 slices plan {sha}"),
            format!("cake serve o/r all +2 slices plan {sha}"),
            format!("cake serve o/r all two slices plan {sha}"),
            format!("cake serve o/r all 2 slices plan {}", sha.to_uppercase()),
            format!("cake serve o/r all 2 slices plan {sha} now"),
            format!("please cake serve o/r all 2 slices plan {sha}"),
            format!("cake serve o/r all 2 slice plan {sha}"),
            format!("cake serve o/r all 2 slices {sha}"),
            format!("cake serve o all 2 slices plan {sha}"),
            format!("cake serve o/r all 99999999999999999999999999 slices plan {sha}"),
            format!("cake serve o/r all 2 slices plan {}", &sha[..63]),
        ] {
            assert_eq!(parse(&text), None, "{text}");
        }
    }

    fn branch(slice: &str, was: Option<&str>, commit: &str) -> Branch {
        Branch {
            slice: slice.into(),
            branch: format!("cake/{slice}"),
            commit: commit.into(),
            was: was.map(String::from),
            requests_sha256: "b".repeat(64),
        }
    }

    #[test]
    fn the_plan_order_text_is_the_format_line_the_request_hash_and_one_line_per_slice() {
        let text = plan_order_text(
            &sha(),
            &[branch("pr/1", None, "c1"), branch("pr/2", Some("c0"), "c2")],
        );
        assert_eq!(
            text,
            format!(
                "cake plan order v2\n{}\npr/1 cake/pr/1 none c1 {b}\npr/2 cake/pr/2 c0 c2 {b}\n",
                sha(),
                b = "b".repeat(64)
            )
        );
    }

    #[test]
    fn the_plan_order_hash_covers_each_commit_and_what_origin_holds() {
        // every pull request already matches the plan: there are no requests, so the request
        // hash is the constant sha256 of `[]`. The order's hash is still the plan's own.
        let no_requests = cake_core::pins::sha256("[]");
        let h = |bs: &[Branch]| plan_order_hash(&no_requests, bs);
        let a = h(&[branch("pr/1", None, "c1"), branch("pr/2", None, "c2")]);
        assert!(is_sha256(&a), "{a}");
        assert_ne!(a, no_requests);
        // the same plan gives the same hash
        assert_eq!(
            a,
            h(&[branch("pr/1", None, "c1"), branch("pr/2", None, "c2")])
        );
        // one slice's commit changed, every request the same
        assert_ne!(
            a,
            h(&[branch("pr/1", None, "c1"), branch("pr/2", None, "c3")])
        );
        // origin holds something for a branch that the order was listed without
        assert_ne!(
            a,
            h(&[branch("pr/1", Some("c0"), "c1"), branch("pr/2", None, "c2")])
        );
        // the slices in another order
        assert_ne!(
            a,
            h(&[branch("pr/2", None, "c2"), branch("pr/1", None, "c1")])
        );
        // a slice's own request hash changed
        let mut other = branch("pr/2", None, "c2");
        other.requests_sha256 = "c".repeat(64);
        assert_ne!(a, h(&[branch("pr/1", None, "c1"), other]));
    }

    #[test]
    fn a_failed_command_reads_as_before_and_gives_its_reason_first_to_a_plan_reply() {
        let e = anyhow::Error::new(Failed {
            what: "git push origin x".into(),
            why: "stale info".into(),
        });
        assert_eq!(format!("{e:#}"), "git push origin x: stale info");
        assert_eq!(reason_first(&e), "stale info (from `git push origin x`)");
        assert_eq!(reason_first(&anyhow::anyhow!("no branch")), "no branch");
    }

    #[test]
    fn replies_are_packed_by_whole_lines() {
        let lines: Vec<String> = ["aaaa", "bbbb", "cccccccccccc", "dd"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(pack(&lines, 9), vec!["aaaa\nbbbb", "ccccccccc", "dd"]);
        assert!(pack(&[], 9).is_empty());
    }
}
