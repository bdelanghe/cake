//! A signed order's plan is the one committed in the target's pinned wip, and no other. `pin` reads it
//! with `git show <wip>:<path>` once, before anything is hashed, and every later read and every child
//! `cake` of this run gets that copy. A plan file on the host cannot change what an order says or sends.
//! A target whose wip is on a box (`box = { url, branch }`) has it fetched from there first, when the
//! serving clone lacks it, and held to the pinned commit (`from_box`).
//!
//! A target's `wip` may instead name a branch (`wip/*`). Then the commit is chosen when an order is
//! made, never after it is signed: `signed-orders` reads origin's head of that branch (`Wip::Head`),
//! bakes and hashes from that commit, and prints it in the order line (`... wip <commit> plan ...`),
//! so the signature names exactly the commit that is baked. `signed-serve` reads no head
//! (`Wip::Order`): each order is carried out from the commit it names (`at_order`).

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

/// Where the commit of a target whose `wip` is a branch comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wip {
    /// origin's head of the branch, read now: what `signed-orders` lists an order for
    Head,
    /// the commit each order names (`at_order`): what `signed-serve` carries out
    Order,
}

/// A full commit id: 40 hex digits.
fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Replace each target's `plan` with a copy of the one committed in its wip. A target whose plan
/// cannot be read that way keeps the reason in `unread`: it gets no order and nothing of it is sent,
/// and the other targets are not affected. A target whose `wip` is a branch keeps it in
/// `wip_branch`; with `Wip::Head` its `wip` becomes origin's head of it, read now.
pub fn pin(targets: &mut Targets, at: Wip) -> Result<Plans> {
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
        let read = if is_commit(&t.wip) {
            committed(t)
        } else {
            match wip_branch(t).map(str::to_string) {
                Err(e) => Err(e),
                Ok(b) => {
                    t.wip_branch = Some(b.clone());
                    match at {
                        Wip::Head => head(t).and_then(|c| {
                            t.wip = c;
                            committed(t)
                        }),
                        Wip::Order => Err(anyhow::anyhow!(
                            "the wip is the branch {b}: it is read at the commit each order names"
                        )),
                    }
                }
            }
        };
        match read {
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

/// The target an order is carried out on. `named` is the wip commit the order names, if it names one.
/// A pinned target is itself (`None`), and an order naming another commit is refused. A target whose
/// wip is a branch needs the commit named: it is fetched from origin's branch when the clone lacks it,
/// and the plan is read from it, as `pin` reads a pinned wip's. Nothing is pushed.
pub fn at_order(t: &Target, named: Option<&str>, plans: &Plans) -> Result<Option<Target>> {
    let Some(branch) = &t.wip_branch else {
        return match named {
            Some(w) if w != t.wip => bail!(
                "the order names wip {w}, and {} is pinned to {}",
                t.repo,
                t.wip
            ),
            _ => Ok(None),
        };
    };
    let Some(wip) = named else {
        bail!(
            "the wip of {} is the branch {branch}, so its order names the commit it was listed at (`cake serve {} ... wip <commit> plan <sha256>`; `cake signed-orders` prints it)",
            t.repo,
            t.repo
        );
    };
    let mut at = t.clone();
    at.wip = wip.to_string();
    at.unread = None;
    at.plan = PathBuf::from(&t.source);
    if !has_commit(&at.clone, wip) {
        fetch_origin(&at, branch)?;
        if !has_commit(&at.clone, wip) {
            bail!(
                "the order's wip {wip} is neither in {} nor on origin's {branch}",
                at.clone.display()
            );
        }
    }
    let text = committed(&at)?;
    let stem = format!("{}.{wip}", t.repo.replace('/', "_"));
    let copy = plans.0.join(format!("{stem}.toml"));
    std::fs::write(&copy, text)?;
    // the pins come from the commit the order names too, never from the commit it was listed at
    let pins = plans.0.join(format!("{stem}.pins"));
    if let Some(p) = committed_pins(&at)? {
        std::fs::write(&pins, p)?;
    }
    at.plan = copy;
    at.pins = pins;
    Ok(Some(at))
}

/// The target's wip branch (`wip_branch`, else `wip`), when it may be one: `wip/*`, a valid branch
/// name, and no box (a box is held to a pinned commit).
fn wip_branch(t: &Target) -> Result<&str> {
    let b = t.wip_branch.as_deref().unwrap_or(t.wip.as_str());
    if !b.starts_with("wip/")
        || git(&t.clone, &["check-ref-format", &format!("refs/heads/{b}")]).is_err()
    {
        bail!(
            "the target's wip `{b}` is not a full commit id, nor a wip branch (wip/*), so it pins nothing"
        );
    }
    if t.from_box.is_some() {
        bail!(
            "the target's wip is the branch {b} and it names a box; a box's wip is a pinned commit: name it"
        );
    }
    Ok(b)
}

fn has_commit(clone: &Path, c: &str) -> bool {
    git(clone, &["cat-file", "-e", &format!("{c}^{{commit}}")]).is_ok()
}

/// Where origin's head of a wip branch is kept in the serving clone: never a branch of its own.
fn kept_head(branch: &str) -> String {
    format!("refs/cake/wip/{branch}")
}

/// Fetch origin's `branch` into `kept_head` (its objects, that ref and `FETCH_HEAD`; nothing else).
fn fetch_origin(t: &Target, branch: &str) -> Result<()> {
    fetch(t, "origin", "origin", branch, &kept_head(branch))
}

/// Origin's head of the target's wip branch, read now: fetched into the serving clone, so the
/// commit is there to bake.
fn head(t: &Target) -> Result<String> {
    let branch = wip_branch(t)?.to_string();
    fetch_origin(t, &branch)?;
    git(
        &t.clone,
        &["rev-parse", "-q", "--verify", &format!("{}^{{commit}}", kept_head(&branch))],
    )
    .with_context(|| format!("origin's head of the wip branch {branch}"))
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
    if !is_commit(&t.wip) {
        bail!("the target's wip `{}` is not a full commit id, so it pins nothing", t.wip);
    }
    if let Some(b) = &t.from_box {
        from_box(t, b)?;
    }
    let o = clone_git(&t.clone)?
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
    // absent is an answer git gives with success and no line; any failure (a wip that is not
    // there, a broken object) is refused, never read as "no pins"
    let path_arg = path.display().to_string();
    let has = clone_git(&t.clone)?
        .args(["ls-tree", "--full-tree", &t.wip, "--", &path_arg])
        .output()?;
    if !has.status.success() {
        bail!(
            "cannot tell whether the pinned wip {} in {} holds the pins {}: {}",
            t.wip,
            t.clone.display(),
            path.display(),
            String::from_utf8_lossy(&has.stderr).trim()
        );
    }
    if has.stdout.is_empty() {
        return Ok(None);
    }
    let o = clone_git(&t.clone)?.args(["show", &spec]).output()?;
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
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WipBox {
    pub url: String,
    pub branch: String,
}

/// The pinned git in `dir`, sealed (`cake_core::pinned_tools::sealed_git`): none of the caller's
/// environment, no system or global configuration.
fn clone_git(dir: &Path) -> Result<Command> {
    // the clone's own configuration checked first, `git_guard::args` over it
    cake_core::git_guard::checked_git(dir, &crate::cli::account_home()?)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = clone_git(dir)?.args(args).output()?;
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
    if has_commit(&t.clone, &t.wip) {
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
    fetch(t, url, &format!("the box {url:?}"), branch, &kept)?;
    let got = git(&t.clone, &["rev-parse", "-q", "--verify", &format!("{kept}^{{commit}}")])?;
    if got != t.wip {
        bail!(
            "the box {url:?} holds {got} for {branch:?}, not the pinned wip {}: nothing is ordered or sent from it until the pin and the box agree",
            t.wip
        );
    }
    Ok(())
}

/// Fetch `branch` from `from` (a box's URL, or `origin`) into the serving clone's `kept` ref, with
/// the limits `from_box` describes: file, ssh and https only, no prompt, no stall past
/// `BOX_FETCH_DEADLINE`. `what` names `from` in an error.
fn fetch(t: &Target, from: &str, what: &str, branch: &str, kept: &str) -> Result<()> {
    // the pinned git, sealed, with the pinned gh as its one credential helper and the pinned ssh
    // the serving clone's own configuration checked first (`git_guard`)
    let mut fetch = cake_core::git_guard::checked_transport_git(&t.clone, &crate::cli::account_home()?)?;
    fetch
        .args(["-c", "protocol.ext.allow=never"])
        .args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=20"])
        .args(cake_core::git_guard::fetch(&["-q", "--no-tags", "--"]))
        .arg(from)
        .arg(format!("+refs/heads/{branch}:{kept}"))
        .env("GIT_ALLOW_PROTOCOL", "file:ssh:https")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            cake_core::pinned_tools::git_ssh_command(
                "-oBatchMode=yes -oConnectTimeout=10 -oServerAliveInterval=10 -oServerAliveCountMax=3",
            )?,
        )
        .stdin(std::process::Stdio::null());
    let Some((status, stderr)) = run_within(fetch, BOX_FETCH_DEADLINE)? else {
        bail!(
            "fetch the wip {branch:?} from {what}: stopped after {} seconds, the most a wip fetch may take",
            BOX_FETCH_DEADLINE.as_secs()
        );
    };
    if !status.success() {
        bail!("fetch the wip {branch:?} from {what}: {stderr}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{committed_pins, run_within};
    use crate::signed::Target;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn plain_git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    fn target(clone: &Path, wip: &str) -> Target {
        toml::from_str(&format!(
            "repo = \"o/r\"\nclone = \"{}\"\nwip = \"{wip}\"\nplan = \"cake/live/pr.toml\"\n",
            clone.display()
        ))
        .unwrap()
    }

    /// A wip with no pins file reads as no pins; a wip git cannot read (a commit that is not
    /// there, a branch that does not resolve, a commit whose tree object is gone) is refused, never
    /// read as "no pins", so an order is not served as if the wip pinned nothing.
    #[test]
    fn a_wip_git_cannot_read_is_refused_not_read_as_no_pins() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        plain_git(r, &["init", "-q"]);
        std::fs::create_dir_all(r.join("cake/live")).unwrap();
        std::fs::write(r.join("cake/live/pr.toml"), "x\n").unwrap();
        plain_git(r, &["add", "-A"]);
        plain_git(r, &["commit", "-q", "-m", "wip"]);
        let head = plain_git(r, &["rev-parse", "HEAD"]);
        assert_eq!(committed_pins(&target(r, &head)).unwrap(), None);

        let missing = "0123456789abcdef0123456789abcdef01234567";
        let e = format!("{:#}", committed_pins(&target(r, missing)).unwrap_err());
        assert!(e.contains("cannot tell whether the pinned wip"), "{e}");
        let e = format!("{:#}", committed_pins(&target(r, "wip/not-there")).unwrap_err());
        assert!(e.contains("cannot tell whether the pinned wip"), "{e}");

        // the tree object of the wip commit removed: the commit is there, its tree is not
        let tree = plain_git(r, &["rev-parse", "HEAD^{tree}"]);
        std::fs::remove_file(r.join(".git/objects").join(&tree[..2]).join(&tree[2..])).unwrap();
        let e = format!("{:#}", committed_pins(&target(r, &head)).unwrap_err());
        assert!(e.contains("cannot tell whether the pinned wip"), "{e}");
    }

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
