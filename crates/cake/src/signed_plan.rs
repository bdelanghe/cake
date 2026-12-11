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
        let pins = plans.0.join(format!("{i}.pins"));
        match committed(t) {
            Ok(text) => {
                std::fs::write(&copy, text)?;
                // the pins beside the plan, from the same commit: absent there, the copy is never
                // written and its path reads as no pins, whatever `cake.pins` the clone holds
                if let Some(p) = committed_pins(t)? {
                    std::fs::write(&pins, p)?;
                }
            }
            Err(e) => t.unread = Some(format!("{e:#}")),
        }
        t.plan = copy;
        t.pins = pins;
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

/// `cake.pins` beside the plan in the pinned wip (called after `committed` checked the paths and
/// the wip): none when the commit has no such file.
fn committed_pins(t: &Target) -> Result<Option<Vec<u8>>> {
    let path = t.plan.parent().unwrap_or(Path::new("")).join("cake.pins");
    let spec = format!("{}:{}", t.wip, path.display());
    let has = Command::new("git")
        .arg("-C")
        .arg(&t.clone)
        .args(["cat-file", "-e", &spec])
        .output()?;
    if !has.status.success() {
        return Ok(None);
    }
    let o = Command::new("git").arg("-C").arg(&t.clone).args(["show", &spec]).output()?;
    if !o.status.success() {
        bail!(
            "the pins {} cannot be read from the pinned wip {} in {}: {}",
            path.display(),
            t.wip,
            t.clone.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(Some(o.stdout))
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

/// The longest a box fetch may take, start to end. ssh's and https's own limits end a box that
/// stops answering; this ends one that answers too slowly to finish, a stuck disk behind an ssh
/// server that still answers, a `file://` box on a hung mount, or an https connect that hangs.
const BOX_FETCH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// Runs `cmd` with stdout discarded and stderr kept, in a process group of its own. When it has
/// not exited within `deadline`, the whole group (it and the ssh it started) is killed and the
/// answer is `None`; otherwise its exit status and trimmed stderr.
fn run_within(
    mut cmd: Command,
    deadline: std::time::Duration,
) -> Result<Option<(std::process::ExitStatus, String)>> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    let end = std::time::Instant::now() + deadline;
    let mut child = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .spawn()?;
    let mut err = child.stderr.take().context("the child's stderr is not piped")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = err.read_to_end(&mut s);
        let _ = tx.send(s);
    });
    loop {
        if let Some(status) = child.try_wait()? {
            // it finished; a process it left behind (an ssh ControlPersist master) may keep
            // stderr open, so wait for the rest of stderr briefly and never fail on it
            let e = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or_default();
            return Ok(Some((status, String::from_utf8_lossy(&e).trim().to_string())));
        }
        if std::time::Instant::now() >= end {
            // the group's id is the child's pid (process_group(0)), and the child is not yet
            // reaped, so the id is still its own: this kills git and the ssh it started
            cake_core::check::kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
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
/// seconds under 1000 bytes a second, and the whole fetch is killed after `BOX_FETCH_DEADLINE`
/// whatever it waits on. A URL that is the name of one of the clone's remotes is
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
    let mut fetch = Command::new("git");
    fetch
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
        .stdin(std::process::Stdio::null());
    let Some((status, stderr)) = run_within(fetch, BOX_FETCH_DEADLINE)? else {
        bail!(
            "fetch the wip {branch:?} from the box {url:?}: stopped after {} seconds, the most a box fetch may take",
            BOX_FETCH_DEADLINE.as_secs()
        );
    };
    if !status.success() {
        bail!("fetch the wip {branch:?} from the box {url:?}: {stderr}");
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

#[cfg(test)]
mod tests {
    use super::run_within;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// A command that ends within the deadline gives back its exit status and its stderr.
    #[test]
    fn a_command_that_ends_gives_its_status_and_stderr() {
        let mut c = Command::new("sh");
        c.args(["-c", "echo nope >&2; exit 3"]);
        let (st, err) = run_within(c, Duration::from_secs(20)).unwrap().unwrap();
        assert_eq!(st.code(), Some(3));
        assert_eq!(err, "nope");
    }

    /// A command that has not ended at the deadline is stopped there, with what it started: the
    /// child it left holding stderr (as git leaves ssh) is killed too, so nothing waits on it.
    #[test]
    fn a_command_that_stalls_is_stopped_with_what_it_started() {
        let d = tempfile::tempdir().unwrap();
        let pid = d.path().join("pid");
        let mut c = Command::new("sh");
        c.args(["-c", &format!("sleep 60 & echo $! > '{}'; wait", pid.display())]);
        let started = Instant::now();
        let out = run_within(c, Duration::from_secs(1)).unwrap();
        assert!(out.is_none(), "a stalled command was reported as finished: {out:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
        let pid = std::fs::read_to_string(&pid).unwrap();
        // killed, it stays a zombie until something reaps it, and `kill -0` still finds a zombie;
        // where nothing reaps orphans (a build sandbox, a container with no init) it stays one,
        // so a zombie (state Z in /proc, where there is a /proc) counts as gone
        let gone = (0..50).any(|_| {
            let zombie = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
                .is_ok_and(|s| s.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')));
            let alive = !zombie
                && Command::new("kill")
                    .args(["-0", pid.trim()])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success();
            if alive {
                std::thread::sleep(Duration::from_millis(100));
            }
            !alive
        });
        assert!(gone, "the child the command started ({}) still runs", pid.trim());
    }
}
