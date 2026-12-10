//! A signed order's plan is the one committed in the target's pinned wip, and no other. `pin` reads it
//! with `git show <wip>:<path>` once, before anything is hashed, and every later read and every child
//! `cake` of this run gets that copy. A plan file on the host cannot change what an order says or sends.
//! A target whose wip is on a box (`box = { url, branch }`) has it fetched from there first, when the
//! serving clone lacks it, and held to the pinned commit (`from_box`).

use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::signed::{Target, Targets};

/// Where cake keeps its live plan; a target that names no `plan` uses it.
pub fn live() -> PathBuf {
    PathBuf::from("cake/live/pr.toml")
}

/// The copies, in a directory only this user can open; removed when the run is done.
pub struct Plans(PathBuf);

impl Drop for Plans {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Replace each target's `plan` with a copy of the one committed in its wip. A target whose plan
/// cannot be read that way keeps the reason in `unread`: it gets no order and nothing of it is sent,
/// and the other targets are not affected.
pub fn pin(targets: &mut Targets) -> Result<Plans> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let name = format!("cake-plans-{}-{}", std::process::id(), now.as_nanos());
    let dir = std::env::temp_dir().join(name);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("make {}", dir.display()))?;
    let plans = Plans(dir);
    for (i, t) in targets.targets.iter_mut().enumerate() {
        t.source = t.plan.display().to_string();
        let copy = plans.0.join(format!("{i}.toml"));
        match committed(t) {
            Ok(text) => std::fs::write(&copy, text)?,
            Err(e) => t.unread = Some(format!("{e:#}")),
        }
        t.plan = copy;
    }
    Ok(plans)
}

/// The plan as the pinned wip holds it.
fn committed(t: &Target) -> Result<Vec<u8>> {
    let inside = |p: &Path| p.components().all(|c| matches!(c, Component::Normal(_)));
    if !inside(&t.plan) {
        bail!(
            "the target's plan `{}` is not a path inside the wip; the plan is read only from the pinned wip commit: commit it there, and name its path or leave `plan` out for {}",
            t.plan.display(),
            live().display()
        );
    }
    if t.wip.len() != 40 || !t.wip.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("the target's wip `{}` is not a full commit id, so it pins nothing", t.wip);
    }
    if let Some(b) = &t.from_box {
        from_box(t, b)?;
    }
    let o = Command::new("git")
        .arg("-C")
        .arg(&t.clone)
        .arg("show")
        .arg(format!("{}:{}", t.wip, t.plan.display()))
        .output()?;
    if !o.status.success() {
        bail!(
            "the plan {} cannot be read from the pinned wip {} in {}: {}",
            t.plan.display(),
            t.wip,
            t.clone.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(o.stdout)
}

/// A wip on a box without push credentials, as the targets file declares it:
/// `box = { url = "<git url or path>", branch = "wip/<name>" }`. The serving clone fetches the
/// branch from there; nothing is ever pushed to it.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WipBox {
    pub url: String,
    pub branch: String,
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Bring the pinned wip into the serving clone from the target's box, when the clone lacks it.
/// The box's branch is fetched into `refs/cake/box/<branch>` (never a branch, never origin's
/// refs) and must be exactly the pinned commit; anything else is an error, and the target then
/// gets no order and nothing of it is sent. A clone that already has the commit is not fetched
/// into: a commit id names its content, so the box has nothing to add.
///
/// What the fetch writes to the serving clone, when it runs (at listing and at carry-out alike):
/// the ref `refs/cake/box/<branch>`, `FETCH_HEAD`, and the box's objects. Nothing else.
///
/// The fetch speaks only file, ssh and https (`GIT_ALLOW_PROTOCOL`, set here over any value the
/// caller had), so an `ext::` URL or a `<helper>::<address>` URL runs no command; it never prompts
/// (`GIT_TERMINAL_PROMPT=0`, ssh in batch mode), so a box that asks for a password fails at once
/// instead of holding every listing. Nor does a box that stalls hold it: ssh gives up on a box it
/// cannot reach in 10 seconds and on one that stops answering in 30, and https gives up after 20
/// seconds under 1000 bytes a second. A URL that is the name of one of the clone's remotes is
/// refused: git would fetch from that remote, not from the box the targets file meant.
fn from_box(t: &Target, b: &WipBox) -> Result<()> {
    let present = git(&t.clone, &["cat-file", "-e", &format!("{}^{{commit}}", t.wip)]).is_ok();
    if present {
        return Ok(());
    }
    let url = b.url.trim();
    if url.is_empty() || url.starts_with('-') || url.contains(|c: char| c.is_whitespace() || c.is_control()) {
        bail!("the target's box url {:?} is not a repository to fetch from; nothing was fetched", b.url);
    }
    if git(&t.clone, &["remote"])?.lines().any(|r| r == url) {
        bail!(
            "the target's box url {url:?} is the name of a remote of {}, so git would fetch from that remote and not from a box; give the box's URL or path; nothing was fetched",
            t.clone.display()
        );
    }
    let branch = b.branch.as_str();
    if !branch.starts_with("wip/")
        || git(&t.clone, &["check-ref-format", &format!("refs/heads/{branch}")]).is_err()
    {
        bail!("the target's box branch {branch:?} is not a wip branch (wip/*); nothing was fetched");
    }
    let kept = format!("refs/cake/box/{branch}");
    let o = Command::new("git")
        .arg("-C")
        .arg(&t.clone)
        .args(["-c", "protocol.ext.allow=never"])
        .args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=20"])
        .args(["fetch", "-q", "--no-tags", "--"])
        .arg(url)
        .arg(format!("+refs/heads/{branch}:{kept}"))
        .env("GIT_ALLOW_PROTOCOL", "file:ssh:https")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -oBatchMode=yes -oConnectTimeout=10 -oServerAliveInterval=10 -oServerAliveCountMax=3",
        )
        .stdin(std::process::Stdio::null())
        .output()?;
    if !o.status.success() {
        bail!(
            "fetch the wip {branch:?} from the box {url:?}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    let got = git(&t.clone, &["rev-parse", "-q", "--verify", &format!("{kept}^{{commit}}")])?;
    if got != t.wip {
        bail!(
            "the box {url:?} holds {got} for {branch:?}, not the pinned wip {}: nothing is ordered or sent from it until the pin and the box agree",
            t.wip
        );
    }
    Ok(())
}
