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

/// One approval: what bobby signed.
#[derive(Debug, PartialEq)]
pub struct Order {
    pub repo: String,
    pub slice: String,
    pub plan_sha256: String,
}

/// The order in `text`, or `None` when it is not exactly `cake serve <repo> <slice> plan <sha256>`.
pub fn parse(text: &str) -> Option<Order> {
    let w: Vec<&str> = text.split_whitespace().collect();
    match w.as_slice() {
        ["cake", "serve", repo, slice, "plan", sha]
            if repo.split('/').count() == 2
                && sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) =>
        {
            Some(Order {
                repo: repo.to_string(),
                slice: slice.to_string(),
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
/// `serve pr --update --github api --only <slice>`, which differs per slice and from the whole-plan
/// dry run. Reads GitHub (gets only), sends nothing.
pub fn slice_plan_hash(cake: &str, t: &Target, repo: &str, slice: &str) -> Result<String> {
    check_base(t)?;
    let plan = t.plan.to_string_lossy().to_string();
    let v: Value = serde_json::from_str(&run(
        &t.clone,
        cake,
        &[
            "serve",
            "pr",
            "--github-repo",
            repo,
            "--update",
            "--github",
            "api",
            "--plan",
            &plan,
            "--wip",
            &t.wip,
            "--only",
            slice,
            "--dry-run",
            "--json",
        ],
    )?)?;
    v["plan_sha256"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| anyhow::anyhow!("{slice}: the dry run printed no plan sha256"))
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

/// Carry out one order; the reply text (a PR link, or why nothing was sent).
fn carry_out(cake: &str, t: &Target, o: &Order) -> Result<String> {
    let plan = t.plan.to_string_lossy().to_string();
    let common = |verb: &[&str]| -> Vec<String> {
        verb.iter()
            .map(|s| s.to_string())
            .chain(
                [
                    "--plan", &plan, "--wip", &t.wip, "--only", &o.slice, "--json",
                ]
                .iter()
                .map(|s| s.to_string()),
            )
            .collect()
    };
    fn args(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }
    // 1. is it still the approved plan? Compute the hash here (a dry run: reads GitHub, sends
    // nothing) so a refusal can say which hash was computed and which was signed.
    let serve: Vec<String> = common(&[
        "serve",
        "pr",
        "--github-repo",
        &o.repo,
        "--update",
        "--github",
        "api",
    ]);
    let computed = slice_plan_hash(cake, t, &o.repo, &o.slice)?;
    if computed != o.plan_sha256 {
        bail!(
            "the plan changed since it was approved, or the signed hash is not this slice's: signed {}, signed-serve computed {computed} for {} {}; nothing was sent (`cake signed-orders` prints the lines to sign)",
            o.plan_sha256,
            o.repo,
            o.slice
        );
    }
    // 2. the slice's branch, baked from the pinned wip, pushed (pr/* only)
    let baked: Value =
        serde_json::from_str(&run(&t.clone, cake, &args(&common(&["bake", "--apply"])))?)?;
    let b = baked["branches"]
        .as_array()
        .and_then(|l| l.iter().find(|b| b["slice"] == o.slice.as_str()))
        .ok_or_else(|| anyhow::anyhow!("{}: bake made no branch", o.slice))?;
    let branch = b["branch"].as_str().unwrap_or("");
    if !branch.starts_with("pr/") && !branch.starts_with("stack/") && !branch.starts_with("cake/") {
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
    // 3. serve exactly the approved plan
    let mut send = serve;
    send.extend(["--expect-plan", &o.plan_sha256].map(String::from));
    let out: Value = serde_json::from_str(&run(&t.clone, cake, &args(&send))?)?;
    // the forge is the environment's: CAKE_FORGE and the proxy variable pass to the child cake
    let forge = cake_forges::select(&cake_forges::Choice {
        github: "api",
        ..Default::default()
    })?;
    let prs: Vec<String> = out["served"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["pr"].as_u64())
        .map(|n| forge.change_url(&o.repo, n))
        .collect();
    let mut prs = prs;
    prs.dedup();
    Ok(if prs.is_empty() {
        format!(
            "{}: served; GitHub already matched the plan (plan sha256 {computed})",
            o.slice
        )
    } else {
        format!(
            "{}: served {} (plan sha256 {computed})",
            o.slice,
            prs.join(" ")
        )
    })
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
        let (reply, to) = if !targets.senders.iter().any(|s| s == from) {
            (None, from.to_string())
        } else {
            let r = match parse(text) {
                None => "not an order: send exactly `cake serve <owner/repo> <slice> plan <sha256>`; nothing was sent".to_string(),
                Some(o) => match targets.targets.iter().find(|t| t.repo == o.repo) {
                    None => format!("{}: not a cake-serve target; nothing was sent", o.repo),
                    Some(t) => carry_out(cake, t, &o)
                        .unwrap_or_else(|e| format!("{}: nothing was sent: {e:#}", o.slice)),
                },
            };
            (Some(r), from.to_string())
        };
        if let Some(r) = &reply {
            let r: String = r.chars().take(780).collect();
            run(state, chitin, &["say", "--as", title, &to, &r])?;
        }
        let _ = run(state, chitin, &["ack", &id, "done"]);
        std::fs::write(&done_path, format!("{done}{id}\n"))?;
        return serve_once(cake, chitin, title, targets, state);
    }
    Ok(())
}
