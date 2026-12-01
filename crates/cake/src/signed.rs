//! `cake signed-serve`: send on Bobby's signature. cake never sends on its own; this acts only on a
//! chitin message from `bobby` (signed with his Secure Enclave key, or his passkey on /approve:
//! chitin verifies both before the message reaches the inbox) whose text is exactly
//!
//!     cake serve <owner/repo> <slice> plan <sha256>
//!
//! naming one slice and the sha256 of the dry-run plan he approved (`cake serve pr --dry-run`
//! prints it). For that slice only, and only for a repo in the targets file, it bakes the slice's
//! branch from the pinned wip, pushes it (`pr/*`, through the repo's pre-push hook), serves it
//! with `--expect-plan` (so a changed plan is refused, nothing sent) and replies to bobby with the
//! PR link. Every message is answered once and acked; processed ids are kept in the state dir.
//!
//! One order may cover a whole plan instead of one slice (docs/signing.md):
//!
//!     cake serve <owner/repo> all <N> slices plan <sha256>
//!
//! where the sha256 is the whole-plan dry run's (no `--only`) and N is the number of slices. It
//! is refused, nothing sent, unless N is the plan's slice count, every slice can be served, and
//! the whole-plan hash recomputed here is the signed one. Then every slice is carried out in plan
//! order by the per-slice steps above, stopping at the first that fails.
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
}

#[derive(Debug, Deserialize)]
pub struct Targets {
    #[serde(rename = "target", default)]
    pub targets: Vec<Target>,
    /// the chitin seats whose order moves a slice (default: bobby alone). Bobby, 2026-11-12: "for cake I
    /// don't want to sign everything in chitin it's easy to pull these prs back if we don't like them so we
    /// should iterate": a served PR is only opened, never merged (merging stays on his `--merge-approval`),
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
    /// the whole-plan dry run's.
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

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(prog)
        .current_dir(dir)
        .args(args)
        .output()
        .with_context(|| format!("run {prog}"))?;
    if !o.status.success() {
        bail!(
            "{prog} {}: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim(),
            String::from_utf8_lossy(&o.stdout).trim()
        );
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
    let plan = t.plan.to_string_lossy().to_string();
    let mut a: Vec<&str> = vec![
        "serve",
        "pr",
        "--github-repo",
        repo,
        "--update",
        "--github",
        "gh",
        "--plan",
        plan.as_str(),
        "--wip",
        t.wip.as_str(),
    ];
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

/// Only these branch names are ever pushed.
fn is_slice_branch(branch: &str) -> bool {
    branch.starts_with("pr/") || branch.starts_with("stack/") || branch.starts_with("cake/")
}

/// One slice's branch as `cake bake` makes it from the pinned wip.
#[derive(Debug)]
pub struct Branch {
    pub slice: String,
    pub branch: String,
    pub commit: String,
}

/// What one plan order covers: every slice's branch, in plan order, and the whole-plan hash.
#[derive(Debug)]
pub struct PlanScope {
    pub branches: Vec<Branch>,
    pub plan_sha256: String,
}

/// What a plan order for `t` covers, or why there is none: the plan's base resolves here, the
/// plan has a slice, every slice can be served on its own (the per-slice dry run `signed-orders`
/// lists it by), and every slice bakes to a branch that may be pushed. Reads GitHub (gets only)
/// and bakes dry (commits in the object store, no ref written); sends nothing.
pub fn plan_scope(cake: &str, t: &Target, repo: &str) -> Result<PlanScope> {
    check_base(t)?;
    let cut = cake_core::cut::Cut::parse(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    if cut.slices.is_empty() {
        bail!("the plan has no slices, so there is no plan order");
    }
    let unservable: Vec<String> = cut
        .slices
        .iter()
        .filter_map(|s| {
            slice_plan_hash(cake, t, repo, &s.id)
                .err()
                .map(|e| format!("{}: {e:#}", s.id))
        })
        .collect();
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
    let mut branches = vec![];
    for s in &cut.slices {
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
        branches.push(Branch {
            slice: s.id.clone(),
            branch,
            commit: b["commit"].as_str().unwrap_or("").to_string(),
        });
    }
    let plan_sha256 = plan_hash(cake, t, repo, None)?;
    Ok(PlanScope {
        branches,
        plan_sha256,
    })
}

/// What pushing a baked branch does to origin, judged from the clone's remote-tracking ref as
/// last fetched (no network): the push itself reads origin again for its lease.
enum Push {
    New,
    Unchanged,
    Forced,
}

fn push_of(t: &Target, b: &Branch) -> Push {
    let spec = format!("refs/remotes/origin/{}^{{commit}}", b.branch);
    match run(&t.clone, "git", &["rev-parse", "--verify", "-q", &spec]) {
        Err(_) => Push::New,
        Ok(c) if c.trim() == b.commit => Push::Unchanged,
        Ok(_) => Push::Forced,
    }
}

/// One line of a `#` comment: never an order, whatever the text holds.
fn comment(text: &str) -> String {
    format!("# {}", text.replace(['\n', '\r'], " "))
}

/// `signed-orders --plan-order`: for every target (or `only_repo`), the one line that orders the
/// whole plan, after `#` lines listing what that signature causes: each slice's branch and
/// whether pushing it is new, unchanged or a force-push with a lease, then the totals. A plan
/// with any slice that cannot be served gets a `#` line saying why and no order, and the `bool`
/// is false.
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
            "{}: one signature serves all {n} slices of {} from wip {}, in this order (each branch compared with origin as {} last fetched it):",
            t.repo,
            t.plan.display(),
            t.wip,
            t.clone.display()
        )));
        let (mut new, mut unchanged, mut forced) = (0usize, 0usize, 0usize);
        for b in &scope.branches {
            let state = match push_of(t, b) {
                Push::New => {
                    new += 1;
                    "new"
                }
                Push::Unchanged => {
                    unchanged += 1;
                    "unchanged"
                }
                Push::Forced => {
                    forced += 1;
                    "force-pushed with a lease"
                }
            };
            lines.push(comment(&format!(
                "{} {}: branch {}, {state}",
                t.repo, b.slice, b.branch
            )));
        }
        lines.push(comment(&format!(
            "{}: {n} branches pushed ({new} new, {unchanged} unchanged, {forced} force-pushed with a lease), one pull request opened or updated per slice; nothing is closed or merged",
            t.repo
        )));
        lines.push(format!(
            "cake serve {} all {n} slices plan {}",
            t.repo, scope.plan_sha256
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
    let prs = send_slice(cake, t, repo, slice, signed)?;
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
    // 1. is it the approved plan, all of it? The count and the whole-plan hash are computed
    // here (dry runs: read GitHub, send nothing) so a refusal can say both sides.
    let scope = plan_scope(cake, t, repo)?;
    if scope.branches.len() != slices {
        bail!(
            "the order names {slices} slices and the plan has {}: signed {slices}, signed-serve counted {} for {repo}; nothing was sent (`cake signed-orders --plan-order` prints the line to sign)",
            scope.branches.len(),
            scope.branches.len()
        );
    }
    if scope.plan_sha256 != signed {
        bail!(
            "the plan changed since it was approved, or the signed hash is not this plan's: signed {signed}, signed-serve computed {} for {repo} all {slices} slices; nothing was sent (`cake signed-orders --plan-order` prints the line to sign)",
            scope.plan_sha256
        );
    }
    // 2. every slice in plan order, each by the one-slice steps and its own fresh hash
    let mut served: Vec<String> = vec![];
    let mut failed: Option<String> = None;
    for b in &scope.branches {
        match slice_plan_hash(cake, t, repo, &b.slice)
            .and_then(|own| send_slice(cake, t, repo, &b.slice, &own))
        {
            Ok(prs) if prs.is_empty() => served.push(format!(
                "{}: served; GitHub already matched the plan",
                b.slice
            )),
            Ok(prs) => served.push(format!("{}: served {}", b.slice, prs.join(" "))),
            Err(e) => {
                let why: String = format!("{e:#}").chars().take(300).collect();
                failed = Some(format!(
                    "{}: failed, so the slices after it were not tried: {why}",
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
    }
    Ok(lines)
}

/// The one-slice steps: bake the slice's branch from the pinned wip, push it (slice branches
/// only), serve it with `--expect-plan <expect>`. The links of the PRs it made or changed.
fn send_slice(
    cake: &str,
    t: &Target,
    repo: &str,
    slice: &str,
    expect: &str,
) -> Result<Vec<String>> {
    let plan = t.plan.to_string_lossy().to_string();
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
    let serve: Vec<String> = common(&[
        "serve",
        "pr",
        "--github-repo",
        repo,
        "--update",
        "--github",
        "gh",
    ]);
    // 1. the slice's branch, baked from the pinned wip, pushed (pr/*, stack/*, cake/* only)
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
    let there = run(
        &t.clone,
        "git",
        &["ls-remote", "origin", &format!("refs/heads/{branch}")],
    )?;
    let lease = there.split_whitespace().next().unwrap_or("");
    run(
        &t.clone,
        "git",
        &[
            "push",
            &format!("--force-with-lease={branch}:{lease}"),
            "origin",
            &format!("refs/heads/{branch}:refs/heads/{branch}"),
        ],
    )?;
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
