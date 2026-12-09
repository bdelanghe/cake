//! A signed order's plan is the one committed in the target's pinned wip, and no other. `pin` reads it
//! with `git show <wip>:<path>` once, before anything is hashed, and every later read and every child
//! `cake` of this run gets that copy. A plan file on the host cannot change what an order says or sends.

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
