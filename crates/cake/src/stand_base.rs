//! The base a cake is stood on, held against origin's trunk tip as GitHub has it now (bobby,
//! 2026-12-17: "cake stand is what should be required and it should be automatic via a watcher.
//! for the cake."). Three parts, one rule:
//! - [`require_stood`]: `cake bake` and `cake serve pr` refuse a cake whose base is not origin's
//!   trunk tip, or whose wip does not hold that tip, and name the fix (`cake stand`);
//! - [`unmoved`]: `cake watch` stands an entry with `stand = true` again only when origin's trunk
//!   (or origin's wip) moved since the recorded stand, so one upstream move is stood once;
//! - [`event`]: the one event a pass emits when a stand changed the record: stood on a new base,
//!   or stopped on a conflict, naming each file and the slices that change it.
//!
//! The tip is read through [`crate::remote_refs::RemoteRefs`]: for a GitHub origin that is
//! cake-gh's client, whose `GET /repos/{repo}/git/ref/heads/{trunk}` the hub keeps and
//! revalidates with its ETag (a 304 when nothing moved); `git ls-remote` is only its fallback for
//! an origin that is not on GitHub (a test's bare repository). Nothing here writes to origin.

use std::io::Write;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::remote_refs::RemoteRefs;
use crate::standing::{self, Outcome};
use crate::watch::Wip;

/// The events file in `cake watch`'s state directory: one CloudEvents JSON object per line.
pub const EVENTS: &str = "stand-events.jsonl";
/// A stand moved the wip onto a new base of origin's trunk.
pub const STOOD: &str = "cake.stand.stood";
/// A stand stopped on a predicted conflict; nothing was moved.
pub const CONFLICT: &str = "cake.stand.conflict";

fn git(dir: &Path, a: &[&str]) -> Result<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(a).output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            a.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn is_commit_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn branch_name(r: &str) -> &str {
    r.strip_prefix("refs/remotes/origin/")
        .or_else(|| r.strip_prefix("origin/"))
        .or_else(|| r.strip_prefix("refs/heads/"))
        .unwrap_or(r)
}

/// The trunk's branch at origin: the plan's `[meta] trunk`, else the base when it names a branch
/// (`main`, `origin/main`), else origin's default branch (a base pinned to a commit).
pub fn trunk_branch(
    meta_trunk: Option<&str>,
    base: &str,
    refs: &RemoteRefs<'_, impl Fn(&[&str]) -> Result<String>>,
) -> Result<String> {
    if let Some(t) = meta_trunk {
        return Ok(branch_name(t).to_string());
    }
    if !is_commit_id(base) {
        return Ok(branch_name(base).to_string());
    }
    refs.default_branch()?.ok_or_else(|| {
        anyhow!("the plan pins its base to {base} and names no trunk, and origin names no default branch, so there is no upstream base to check")
    })
}

/// Refuses unless the cake is stood on origin's trunk tip as origin has it now: the plan's base
/// resolves, in `repo`, to that very commit, and the wip holds it. `verb` (`baked`, `sent`) ends
/// the refusal. A repository with no `origin` has no upstream base to be stale against: it is
/// said on stderr and not checked.
pub fn require_stood(
    repo: &Path,
    wip: &str,
    base: &str,
    meta_trunk: Option<&str>,
    github: &str,
    verb: &str,
) -> Result<()> {
    if git(repo, &["remote", "get-url", "--", "origin"]).is_err() {
        eprintln!("no origin: there is no upstream base to be stood on, so the stand is not checked");
        return Ok(());
    }
    let refs = RemoteRefs::new("origin", github, |a| git(repo, a));
    let trunk = trunk_branch(meta_trunk, base, &refs)?;
    let tip = refs
        .branch(&trunk)
        .with_context(|| format!("origin's {trunk} could not be read, so the stand is unchecked; nothing was {verb}"))?
        .ok_or_else(|| anyhow!("origin has no {trunk}, the cake's trunk, so the stand cannot be checked; nothing was {verb}"))?;
    let fix = format!(
        "stand it first: `cake stand --wip {wip} --onto origin/{trunk} --fetch --flatten --apply` in the clone, then re-ice (or let `cake watch` stand it: an entry with `stand = true`)"
    );
    match git(repo, &["rev-parse", "-q", "--verify", &format!("{base}^{{commit}}")]) {
        Ok(b) if b == tip => {}
        Ok(b) => bail!(
            "the cake is not stood on the current upstream base: its base `{base}` is {b}, origin's {trunk} is at {tip}; {fix}; nothing was {verb}"
        ),
        Err(_) => bail!(
            "the cake's base `{base}` is not a commit here, and origin's {trunk} is at {tip}; {fix}; nothing was {verb}"
        ),
    }
    if git(repo, &["merge-base", "--is-ancestor", &tip, wip]).is_err() {
        bail!(
            "the cake is not stood on the current upstream base: the wip {wip} does not hold origin's {trunk} at {tip}; {fix}; nothing was {verb}"
        );
    }
    Ok(())
}

/// What `cake watch` keeps instead of standing, when nothing moved since the recorded stand
/// `prev`: origin's trunk is still the recorded base and origin's wip is the one the stand left
/// (a stand that finished), the one it stopped on (a conflict), or the one it was stood from (an
/// Empathic stand whose push waits for the signed order). `None`: stand, as before. Reads
/// origin (two refs, through the hub when origin is on GitHub); writes nothing.
pub fn unmoved(w: &Wip, prev: Option<&Value>, github: &str, now: u64) -> Option<Outcome> {
    let prev: Outcome = serde_json::from_value(prev?.clone()).ok()?;
    if prev.base.is_empty() || prev.transient.is_some() {
        return None;
    }
    let refs = RemoteRefs::new("origin", github, |a| git(&w.clone, a));
    let trunk = standing::stand_branch(&w.clone, &w.dir.join("plan.toml"), &refs).ok()?;
    let [wip_tip, trunk_tip] = refs
        .read([&format!("refs/heads/{}", w.branch), &format!("refs/heads/{trunk}")])
        .ok()?;
    let (wip_tip, trunk_tip) = (wip_tip?, trunk_tip?);
    if trunk_tip != prev.base {
        return None;
    }
    let state = prev.state.clone();
    match state.as_str() {
        standing::NOT_BEHIND | standing::STOOD_PUSHED if wip_tip == prev.to => Some(Outcome {
            state: standing::NOT_BEHIND.into(),
            behind: 0,
            from: wip_tip.clone(),
            to: wip_tip,
            backups: vec![],
            reason: String::new(),
            at: now,
            unsigned: false,
            skips: 0,
            conflicts: vec![],
            ..prev
        }),
        standing::UNTOUCHED if !prev.conflicts.is_empty() && wip_tip == prev.from => Some(prev),
        // an Empathic stand whose push waits for the signed order: origin's wip is still the one it
        // was stood from, so standing it again would only make the same commit again. Not under
        // `unattended_wip_push`, whose pass pushes the stand it makes (or says why it did not)
        standing::WAITS_SIGNATURE
            if w.unattended_wip_push.is_none() && wip_tip == prev.from =>
        {
            Some(prev)
        }
        _ => None,
    }
}

/// The one event for `now`, the stand a pass just recorded over `prev`: [`STOOD`] when the wip was
/// moved onto a base, [`CONFLICT`] when a predicted conflict stopped it. None when the record says
/// what it said before (the same state on the same base), for a skip, and for any other outcome
/// (those stay the attention page's). Its id is derived from the target, the base and the kind,
/// so a reader can drop a repeat.
pub fn event(w: &Wip, prev: Option<&Value>, now: &Outcome) -> Option<Value> {
    if now.transient.is_some() || now.base.is_empty() {
        return None;
    }
    let kind = match now.state.as_str() {
        standing::STOOD_PUSHED | standing::WAITS_SIGNATURE => STOOD,
        standing::UNTOUCHED if !now.conflicts.is_empty() => CONFLICT,
        _ => return None,
    };
    if let Some(p) = prev
        && p["state"] == now.state.as_str()
        && p["base"] == now.base.as_str()
    {
        return None;
    }
    let subject = format!("{}#{}", w.repo, w.branch);
    Some(json!({
        "specversion": "1.0",
        "id": format!("{subject}@{}:{kind}", now.base),
        "source": "cake/watch",
        "type": kind,
        "subject": subject,
        "time": now.at,
        "datacontenttype": "application/json",
        "data": {
            "repo": w.repo,
            "branch": w.branch,
            "stand": now.stand,
            "base": now.base,
            "state": now.state,
            "from": now.from,
            "to": now.to,
            "unsigned": now.unsigned,
            "conflicts": now.conflicts,
            "reason": now.reason,
        },
    }))
}

/// Append `ev` to the events file in `state`, one line.
pub fn emit(state: &Path, ev: &Value) -> Result<()> {
    let at = state.join(EVENTS);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&at)
        .with_context(|| format!("open {}", at.display()))?;
    writeln!(f, "{ev}").with_context(|| format!("write {}", at.display()))?;
    Ok(())
}
