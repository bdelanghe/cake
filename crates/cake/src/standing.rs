//! `cake stand --all`: stand every wip of a targets file, so a wip that main left behind is moved
//! onto it again without anyone asking. One target at a time, each on its own, holding a lock in
//! the clone's git directory for the whole target (a second run, or `cake watch` beside it, finds
//! the lock and leaves the wip untouched):
//! 1. one fetch in the target's clone, of exactly two branches with explicit refspecs (the
//!    clone's own fetch refspec is not trusted to cover them): the stand (`origin/<trunk>`, the
//!    plan's `[meta] trunk`, else origin's default branch) and origin's wip, whose commit is the
//!    lease of the push in step 6. A dry run fetches too, so it writes objects and those two
//!    remote-tracking refs, and the push's dry run reads GitHub;
//! 2. origin's wip already has the stand: nothing to do, and it says so. A local wip with commits
//!    origin's wip lacks is never stood here (the flatten would carry them and the push would
//!    publish them unasked), unless its tip is cake's own recorded flatten of what origin holds
//!    (`refs/cake/flat/*`, a stand of an earlier run whose push did not happen);
//! 3. else the stand of `cake stand --onto origin/<trunk> --flatten --apply` (cake-core
//!    `stand.rs`): the same proof, the same tree check (the result's tree is the three-way merge
//!    of the wip and the stand), the same `backup/wip-*` branches for the old tips;
//! 4. anything that would refuse, a predicted conflict (no side ref is written: cake resolves
//!    nothing here), a failed tree check, uncommitted changes, a side ref with decisions waiting:
//!    the wip is left exactly as it was and the reason is reported;
//! 5. after the stand, the re-ice `cake stand --apply` tells its owner to run: `cake sync --onto
//!    origin/<trunk> --apply` (when there is a `cake.lock`) and `cake ice`, on the target's own
//!    plan files. If that fails, the plan files are put back, and the wip too when it is still
//!    the commit the stand made and its checkout can go back without losing an edit (`reset
//!    --keep`); otherwise the outcome says the stand was NOT undone (the backups stay);
//! 6. the push, only through `cake stand --push`'s steps (`crate::wip_push::run`), leased on the
//!    commit step 1 read and sending only the commit this run stood (or found stood): if the
//!    local wip or origin's wip is anything else by then, nothing is sent. The re-ice runs before
//!    the push, so a refused push leaves plan files iced against a wip only the clone has. An
//!    Empathic repository is never pushed by `cake stand --all`: the stand and the re-ice
//!    happen in the clone, and the push waits for the owner's signed order. No flag or option
//!    of `cake stand --all` changes that; Empathic is recognised by the name, the remote's URL and
//!    GitHub's answer (`wip_push`), the last read through the configured GitHub. The one
//!    exception is not `cake stand --all`'s: a `cake watch` entry that declares
//!    `unattended_wip_push = "<its wip>"` has that one wip pushed without a signature, through the
//!    same `wip_push::run`, which checks the declaration (docs/signing.md, "Unattended wip push").
//!    The outcome then says so, with both commits, and `unsigned` is true.
//!
//! A wip stood in an earlier run whose push did not happen (refused, or Empathic) is not stood
//! again: the stand finds nothing to do and the push step runs again.
//!
//! `cake watch` calls the same [`stand_target`] at the start of each pass for an entry with
//! `stand = true`, and keeps the outcome as the target's [`RECORD`].

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::watch::Wip;

pub const NOT_BEHIND: &str = "not-behind";
pub const WOULD_STAND: &str = "would-stand";
pub const WOULD_SEND: &str = "would-send";
pub const STOOD_PUSHED: &str = "stood-and-pushed";
pub const WAITS_SIGNATURE: &str = "stood-push-waits-signature";
pub const PUSH_REFUSED: &str = "stood-push-refused";
pub const REICE_FAILED: &str = "reice-failed";
pub const UNTOUCHED: &str = "left-untouched";
/// the stand failed after it moved the wip, and the wip could not be put back
pub const STAND_FAILED: &str = "stand-failed";

/// The states that need the owner on the attention page: cake tried to stand the wip and could
/// not finish (the push waiting for his signature included).
pub const STUCK: [&str; 5] = [UNTOUCHED, REICE_FAILED, PUSH_REFUSED, WAITS_SIGNATURE, STAND_FAILED];

/// The last stand of a target, beside its plan unless the entry names a `stand_record`: `cake
/// watch` overwrites it each pass, so there is one record per target, and `cake serve ui` reads
/// it for the "behind" item.
pub const RECORD: &str = "stand.json";

/// Where the target's stand record is: its `stand_record`, else `<dir>/stand.json`.
pub fn record_path(w: &Wip) -> std::path::PathBuf {
    w.stand_record.clone().unwrap_or_else(|| w.dir.join(RECORD))
}

/// Write `o` as the target's one stand record, whole or not at all (a reader sees the old record or
/// the new), creating its directory. The temporary file is this process's own.
pub fn record(w: &Wip, o: &Outcome) -> Result<()> {
    let at = record_path(w);
    let dir = at
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let name = at.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string(o)?)?;
    std::fs::rename(&tmp, &at).with_context(|| format!("write {}", at.display()))?;
    Ok(())
}

pub struct Opts<'a> {
    /// the cake binary, for the re-ice
    pub cake: &'a str,
    /// `gh`, or a loopback fakehub (GitHub's default branch and name are read before a push)
    pub github: &'a str,
    pub apply: bool,
    /// unix seconds: names the backup branches
    pub now: u64,
    /// honour an Empathic entry's `unattended_wip_push` declaration: `cake watch` only. `cake
    /// stand --all` passes false, so there an Empathic wip always waits for the signed order.
    pub unattended: bool,
    /// where a push under `unattended_wip_push` is written down before it is made
    /// (`<watch state>/unattended-wip-push.jsonl`); without it, no such push is made
    pub audit: Option<&'a Path>,
}

/// The audit file of pushes without a signature, in `cake watch`'s state directory.
pub const AUDIT: &str = "unattended-wip-push.jsonl";

/// Where a stand whose re-ice finished is recorded in the clone: the stood commit. Under
/// `unattended_wip_push`, only a wip equal to it is pushed.
fn stood_ref(wip: &str) -> String {
    format!("refs/cake/stood/{wip}")
}

/// What standing one target did.
#[derive(Debug, Serialize, Clone)]
pub struct Outcome {
    pub repo: String,
    pub branch: String,
    /// `not-behind`, `would-stand`, `would-send` (a dry run of the push of a wip stood earlier),
    /// `stood-and-pushed`, `stood-push-waits-signature`, `stood-push-refused`, `reice-failed`,
    /// `left-untouched`, `stand-failed`
    pub state: String,
    /// the stand, `origin/<trunk>`
    pub stand: String,
    /// how many commits of the stand origin's wip lacked when it was read
    pub behind: usize,
    /// origin's wip as read in step 1: the lease
    pub from: String,
    /// the stood wip (or what it would be)
    pub to: String,
    /// the branches that keep the old tips
    pub backups: Vec<String>,
    /// how many `backup/wip-*` branches the clone holds now: nothing prunes them, and after a
    /// push they are the only copy of the history origin had
    pub backups_in_clone: usize,
    /// why, in words; empty when there is nothing to say
    pub reason: String,
    /// unix seconds of the stand: a reader tells a fresh record from a stale one by it
    pub at: u64,
    /// true when the wip was pushed under `unattended_wip_push`: no signature covers that push
    pub unsigned: bool,
}

impl Outcome {
    /// Whether this target needs its owner: it was left untouched, or stood but not finished.
    pub fn needs_attention(&self) -> bool {
        [UNTOUCHED, REICE_FAILED, PUSH_REFUSED, STAND_FAILED].contains(&self.state.as_str())
    }

    /// One plain line.
    pub fn line(&self) -> String {
        let s = |x: &str| x.chars().take(12).collect::<String>();
        let (a, b) = (s(&self.from), s(&self.to));
        let who = format!("{} {}", self.repo, self.branch);
        let kept = if self.backups.is_empty() {
            String::new()
        } else {
            format!(
                " (old tips kept on {}; {} backup branches in the clone)",
                self.backups.join(", "),
                self.backups_in_clone
            )
        };
        match self.state.as_str() {
            NOT_BEHIND => format!("{who}: not behind {}, nothing to do", self.stand),
            WOULD_STAND => format!(
                "{who}: {} behind {}; dry run, would stand {a} -> {b}; nothing changed (--apply stands it){}",
                self.behind,
                self.stand,
                if self.reason.is_empty() {
                    String::new()
                } else {
                    format!("; {}", self.reason)
                }
            ),
            WOULD_SEND => format!(
                "{who}: stood earlier on {}; dry run, would push {a} -> {b}; nothing sent",
                self.stand
            ),
            STOOD_PUSHED => format!(
                "{who}: stood on {} and pushed {a} -> {b}{kept}{}",
                self.stand,
                if self.reason.is_empty() {
                    String::new()
                } else {
                    format!("; {}", self.reason)
                }
            ),
            WAITS_SIGNATURE => format!(
                "{who}: stood on {} in the clone, {a} -> {b}{kept}; the push waits for the owner's signed order: {}",
                self.stand, self.reason
            ),
            PUSH_REFUSED => format!(
                "{who}: stood on {} in the clone, {a} -> {b}{kept}; push refused: {}",
                self.stand, self.reason
            ),
            // the reason says whether the stand was undone
            REICE_FAILED => format!("{who}: re-ice failed: {}", self.reason),
            STAND_FAILED => format!("{who}: the stand failed after it moved the wip: {}", self.reason),
            _ => format!("{who}: left untouched: {}", self.reason),
        }
    }
}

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

fn commit_of(dir: &Path, r: &str) -> Option<String> {
    git(dir, &["rev-parse", "-q", "--verify", &format!("{r}^{{commit}}")])
        .ok()
        .filter(|s| !s.is_empty())
}

/// The stand's branch name at origin: the plan's `[meta] trunk`, else origin's default branch
/// (the clone's `origin/HEAD`, else what origin itself says its HEAD is). Refused unless it is a
/// valid branch name.
fn stand_branch(clone: &Path, plan: &Path) -> Result<String> {
    let mut trunk = None;
    if let Ok(t) = std::fs::read_to_string(plan) {
        let cut = cake_core::cut::Cut::parse(&t)
            .with_context(|| format!("the plan {} does not parse", plan.display()))?;
        trunk = cut
            .meta
            .trunk
            .as_deref()
            .map(|t| t.strip_prefix("origin/").unwrap_or(t).to_string());
    }
    let trunk = match trunk {
        Some(t) => t,
        None => {
            let head = git(clone, &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"])
                .ok()
                .and_then(|h| h.strip_prefix("origin/").map(String::from))
                .filter(|b| !b.is_empty());
            match head {
                Some(h) => h,
                None => git(clone, &["ls-remote", "--symref", "--", "origin", "HEAD"])?
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("ref: refs/heads/")?
                            .split_once('\t')
                            .map(|(b, _)| b.to_string())
                    })
                    .ok_or_else(|| {
                        anyhow!("the plan names no trunk and origin names no default branch, so there is no stand")
                    })?,
            }
        }
    };
    if trunk.is_empty()
        || trunk.starts_with('-')
        || git(clone, &["check-ref-format", &format!("refs/heads/{trunk}")]).is_err()
    {
        bail!("`{trunk}` is not a branch name, so it cannot be the stand");
    }
    Ok(trunk)
}

/// The lock that keeps two standing runs (`cake stand --all`, `cake watch`) off one clone at
/// once: a file created exclusively in the clone's git directory, holding the holder's pid. A
/// lock whose holder is no longer running is taken over. Removed when dropped.
struct Lock(std::path::PathBuf);

impl Lock {
    fn take(clone: &Path) -> Result<Lock> {
        let dir = git(clone, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let path = Path::new(&dir).join("cake-stand.lock");
        for _ in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => {
                    use std::io::Write;
                    writeln!(f, "{}", std::process::id())?;
                    return Ok(Lock(path));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let pid = std::fs::read_to_string(&path).unwrap_or_default();
                    let pid = pid.trim();
                    let alive = !pid.is_empty()
                        && pid.chars().all(|c| c.is_ascii_digit())
                        && Command::new("kill")
                            .args(["-0", pid])
                            .stderr(std::process::Stdio::null())
                            .status()
                            .is_ok_and(|s| s.success());
                    if alive {
                        bail!(
                            "another standing run holds this clone (pid {pid}, lock {}); the wip is left for it",
                            path.display()
                        );
                    }
                    // its holder is gone: take it over
                    let _ = std::fs::remove_file(&path);
                }
                Err(e) => {
                    return Err(e).with_context(|| format!("create the lock {}", path.display()));
                }
            }
        }
        bail!("could not take the lock {}", path.display())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether the target is an Empathic repository: by its name, or by where its origin points.
/// Such a wip is never pushed from here.
pub fn is_empathic(w: &Wip) -> Result<bool> {
    let by_name = cake_sign::repo_name(&w.repo)?.starts_with("empathic/");
    let url = git(&w.clone, &["remote", "get-url", "--all", "origin"]).unwrap_or_default();
    Ok(by_name || url.to_ascii_lowercase().contains("empathic/"))
}

/// Why the stand of `r` must not be applied here, every reason; empty when it may be. A flatten's
/// conflicts are decisions for a person, so they refuse here (no side ref is written).
fn refusals(r: &cake_core::stand::Report) -> Vec<String> {
    let mut v = r.refusals.clone();
    for c in &r.rebase.conflicts {
        v.push(format!(
            "predicted conflict with {} in {}: cake resolves nothing here; `cake stand --wip {} --onto {} --fetch --flatten --apply` in the clone writes the decisions to a side ref",
            r.stand,
            c.files.join(", "),
            r.wip,
            r.stand
        ));
    }
    if let Some(s) = &r.live_side_ref {
        v.push(format!(
            "decisions wait on the side ref {s}: finish them with `cake stand --wip {} --flatten --resolve {s} --apply`",
            r.wip
        ));
    }
    if r.rebase.conflicts.is_empty() && r.rebase.tree_matches.is_none() {
        v.push("the result was not checked against the three-way merge of the wip and the stand".into());
    }
    if v.is_empty() && !r.clean {
        v.push(format!(
            "the stand is not clean (see `cake stand --wip {} --onto {} --flatten`)",
            r.wip, r.stand
        ));
    }
    v
}

/// The re-ice after a stand, on the target's own plan files, as `cake watch` runs it: `cake sync
/// --apply` onto the stand when there is a lock, then `cake ice`. On failure the plan files are
/// put back as they were.
fn reice(w: &Wip, o: &Opts, stand: &str, tip: &str) -> Result<()> {
    let plan = w.dir.join("plan.toml");
    if !plan.is_file() {
        return Ok(());
    }
    let files = ["plan.toml", "cake.lock", "cake.pins"].map(|f| w.dir.join(f));
    let saved: Vec<Option<Vec<u8>>> = files.iter().map(|p| std::fs::read(p).ok()).collect();
    let s = |p: &Path| p.to_string_lossy().to_string();
    let common = [
        "--plan".to_string(),
        s(&files[0]),
        "--lock".into(),
        s(&files[1]),
        "--pins".into(),
        s(&files[2]),
        "--wip".into(),
        tip.to_string(),
    ];
    let call = |verb: &[&str]| -> Result<()> {
        let out = Command::new(o.cake)
            .current_dir(&w.clone)
            .args(verb)
            .args(&common)
            .output()
            .with_context(|| format!("run {}", o.cake))?;
        if !out.status.success() {
            bail!(
                "cake {}: {}{}",
                verb.join(" "),
                String::from_utf8_lossy(&out.stderr).trim(),
                String::from_utf8_lossy(&out.stdout).trim()
            );
        }
        Ok(())
    };
    let done = (|| -> Result<()> {
        if files[1].is_file() {
            call(&["sync", "--apply", "--onto", stand])?;
        }
        call(&["ice"])
    })();
    if done.is_err() {
        for (p, was) in files.iter().zip(&saved) {
            let _ = match was {
                Some(b) => std::fs::write(p, b),
                None => std::fs::remove_file(p).or(Ok(())),
            };
        }
    }
    done
}

/// The worktree that has `wip` checked out, if any.
fn holder(clone: &Path, wip: &str) -> Option<String> {
    let list = git(clone, &["worktree", "list", "--porcelain"]).ok()?;
    let mut path = None;
    for l in list.lines() {
        if let Some(p) = l.strip_prefix("worktree ") {
            path = Some(p.to_string());
        } else if l == format!("branch refs/heads/{wip}") {
            return path;
        }
    }
    None
}

/// Put the wip back at `old` (no local wip: remove the one the stand made), only from `made`, the
/// commit the stand made: a wip that is anything else by now holds work this run did not make,
/// and stays. A checkout of the wip goes back with `reset --keep`, which refuses rather than drop
/// an edit. The backups stay. Ok says what happened; Err says the stand was NOT undone, and why.
fn undo_stand(clone: &Path, wip: &str, old: Option<&str>, made: &str) -> Result<String, String> {
    let refname = format!("refs/heads/{wip}");
    let not = |why: String| {
        format!("the stand was NOT undone: {why}; {wip} is left at what the stand made, and the old tips are on the backups")
    };
    match commit_of(clone, &refname) {
        Some(now) if now == made => {}
        Some(now) => return Err(not(format!("{wip} is {now} now, not {made}, the commit the stand made"))),
        None => return Err(not(format!("{wip} is gone"))),
    }
    let moved = match (old, holder(clone, wip)) {
        // HEAD of that checkout is the wip, at `made`: reset --keep moves the branch and its files
        // together, and aborts with nothing changed if an edit would be lost
        (Some(old), Some(h)) => git(Path::new(&h), &["reset", "--keep", "--quiet", old]),
        // no checkout: compare-and-swap from `made`
        (Some(old), None) => git(
            clone,
            &["update-ref", "-m", "cake stand: undo", &refname, old, made],
        ),
        (None, _) => git(clone, &["update-ref", "-d", &refname, made]),
    };
    match (moved, old) {
        (Ok(_), Some(o)) if commit_of(clone, &refname).as_deref() == Some(o) => {
            Ok(format!("the stand was undone: {wip} is back at {o}, as it was"))
        }
        (Ok(_), Some(o)) => Err(not(format!("{wip} did not end at {o}"))),
        (Ok(_), None) => Ok(format!("the stand was undone: {wip}, which the stand made, is removed again")),
        (Err(e), _) => Err(not(format!("{e:#}"))),
    }
}

/// How many `backup/wip-*` branches the clone holds.
fn backups_in(clone: &Path) -> usize {
    git(clone, &["for-each-ref", "--format=%(refname)", "refs/heads/backup/"])
        .map(|l| l.lines().filter(|r| r.starts_with("refs/heads/backup/wip-")).count())
        .unwrap_or(0)
}

/// Stand one target (see the module docs). Never an error: whatever happened is in the outcome.
pub fn stand_target(w: &Wip, o: &Opts) -> Outcome {
    let mut out = Outcome {
        repo: w.repo.clone(),
        branch: w.branch.clone(),
        state: String::new(),
        stand: String::new(),
        behind: 0,
        from: String::new(),
        to: String::new(),
        backups: vec![],
        backups_in_clone: 0,
        reason: String::new(),
        at: o.now,
        unsigned: false,
    };
    let done = Lock::take(&w.clone).and_then(|_lock| attempt(w, o, &mut out));
    if let Err(e) = done {
        if out.state.is_empty() {
            out.state = UNTOUCHED.into();
        }
        out.reason = format!("{e:#}").replace('\n', " ");
    }
    out.backups_in_clone = backups_in(&w.clone);
    out
}

/// The local wip's commits that are neither on origin's wip nor on the stand, unless the local
/// tip is cake's own recorded flatten of what origin's wip holds (then none).
fn unpushed(c: &Path, origin_tip: &str, stand_tip: &str, local: &str) -> Result<Vec<String>> {
    let extra = git(c, &["rev-list", local, "--not", origin_tip, stand_tip])?;
    if extra.is_empty() {
        return Ok(vec![]);
    }
    // a stand of an earlier run whose push did not happen: cake recorded the flatten's source,
    // and origin's wip holds all of it
    if let Some(src) = commit_of(c, &format!("refs/cake/flat/{local}"))
        && git(c, &["merge-base", "--is-ancestor", &src, origin_tip]).is_ok()
    {
        return Ok(vec![]);
    }
    Ok(extra.lines().map(String::from).collect())
}

fn attempt(w: &Wip, o: &Opts, out: &mut Outcome) -> Result<()> {
    let (c, wip) = (&w.clone, w.branch.as_str());
    if !wip.starts_with("wip/") || git(c, &["check-ref-format", &format!("refs/heads/{wip}")]).is_err() {
        bail!("`{wip}` is not a wip branch (wip/*): only a wip is stood");
    }
    let plan = w.dir.join("plan.toml");
    let trunk = stand_branch(c, &plan)?;
    out.stand = format!("origin/{trunk}");
    // 1. one fetch, of the stand and origin's wip only, by explicit refspecs: origin's wip is the
    // lease of the push below
    git(
        c,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            "origin",
            &format!("+refs/heads/{trunk}:refs/remotes/origin/{trunk}"),
            &format!("+refs/heads/{wip}:refs/remotes/origin/{wip}"),
        ],
    )
    .context("git fetch of the stand and the wip from origin failed (origin must have both; the first push of a wip is its owner's own), so they would be stale")?;
    let Some(stand_tip) = commit_of(c, &format!("refs/remotes/origin/{trunk}")) else {
        bail!("origin has no {trunk}, the stand");
    };
    let Some(origin_tip) = commit_of(c, &format!("refs/remotes/origin/{wip}")) else {
        bail!("origin has no {wip}: the first push of a wip is its owner's own");
    };
    out.from = origin_tip.clone();
    // 2. origin's wip already has the stand: nothing to do
    out.behind = git(c, &["rev-list", "--count", &format!("{origin_tip}..{stand_tip}")])?
        .parse()
        .unwrap_or(0);
    if out.behind == 0 {
        out.state = NOT_BEHIND.into();
        out.to = origin_tip;
        return Ok(());
    }
    // local commits origin never had are not this verb's to publish
    if let Some(local) = commit_of(c, &format!("refs/heads/{wip}")) {
        let extra = unpushed(c, &origin_tip, &stand_tip, &local)?;
        if !extra.is_empty() {
            bail!(
                "the local {wip} has {} commit(s) origin's {wip} lacks ({}): a stand would carry them and the push would publish them, so the wip is left for its owner to push or drop",
                extra.len(),
                extra
                    .iter()
                    .take(3)
                    .map(|s| s.chars().take(12).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    // 3. the stand, flattened onto origin/<trunk> (the remote-tracking ref this run fetched), with
    // the same proof and tree check
    let opts = cake_core::stand::Opts {
        repo: c.clone(),
        wip: Some(wip.to_string()),
        onto: Some(format!("refs/remotes/origin/{trunk}")),
        remote: "origin".into(),
        plan: plan.to_string_lossy().to_string(),
        apply: o.apply,
        flatten: true,
        from: None,
        resolve: None,
        restack: false,
        now: o.now,
    };
    let mut rep = cake_core::stand::report(&opts)?;
    let empathic = is_empathic(w)?;
    // under `unattended_wip_push` a stand starts only from what origin had: the local wip is
    // origin's wip or behind it, so the push can publish nothing origin never had (a wip an
    // earlier pass stood is the no-op path, checked against its record before the push)
    let under = empathic && o.unattended && w.unattended_wip_push.is_some();
    if under
        && !rep.rebase.noop
        && let Some(local) = rep.local_tip.as_deref()
        && local != origin_tip
        && git(c, &["merge-base", "--is-ancestor", local, &origin_tip]).is_err()
    {
        bail!(
            "the local {wip} ({local}) is neither origin's {wip} ({origin_tip}) nor behind it: under unattended_wip_push a stand starts only from what origin had, so the wip is left for its owner"
        );
    }
    // the one commit step 6 may send: the stand this run made, or the one an earlier run made
    let stood;
    if rep.rebase.noop {
        stood = rep
            .local_tip
            .clone()
            .ok_or_else(|| anyhow!("there is no local {wip} to push"))?;
    } else {
        // 4. any refusal: the wip stays exactly as it was
        let why = refusals(&rep);
        if !why.is_empty() {
            bail!("{}", why.join("; "));
        }
        out.to = rep.rebase.predicted_tip.clone().unwrap_or_default();
        if !o.apply {
            out.state = WOULD_STAND.into();
            if empathic {
                out.reason = "Empathic: the push would wait for the owner's signed order".into();
            }
            return Ok(());
        }
        let old_local = rep.local_tip.clone();
        let refname = format!("refs/heads/{wip}");
        if let Err(e) = cake_core::stand::apply(&opts, &mut rep) {
            // apply puts the wip back on its own failures; if it did not, the wip moved
            let now = commit_of(c, &refname);
            if now == old_local {
                bail!("{e:#}");
            }
            let now = now.unwrap_or_default();
            match undo_stand(c, wip, old_local.as_deref(), &now) {
                Ok(undone) => bail!("{e:#}; {undone}"),
                Err(not) => {
                    out.state = STAND_FAILED.into();
                    bail!("{e:#}; the wip moved to {now}, and {not}");
                }
            }
        }
        let a = rep
            .applied
            .as_ref()
            .ok_or_else(|| anyhow!("the stand moved nothing"))?;
        out.backups = std::iter::once(a.backup.clone())
            .chain(a.backup_remote.clone())
            .collect();
        out.to = a.new_tip.clone();
        // 5. the re-ice; failed, the stand is undone when that is safe
        if let Err(e) = reice(w, o, &out.stand, &a.new_tip) {
            out.state = REICE_FAILED.into();
            let undo = undo_stand(c, wip, old_local.as_deref(), &a.new_tip).unwrap_or_else(|n| n);
            bail!("{e:#}; {undo}");
        }
        stood = a.new_tip.clone();
        // the stand and its re-ice both finished: recorded in the clone. A failure here only
        // means a declared push waits for the signature below
        let _ = git(c, &["update-ref", &stood_ref(wip), &stood]);
    }
    out.to = stood.clone();
    // 6. the push, through `cake stand --push`'s steps only; never for Empathic, except the one
    // branch an entry declares, and only when `cake watch` runs this
    let declared = match (&w.unattended_wip_push, o.unattended) {
        (Some(d), true) if empathic => Some(d.as_str()),
        _ if empathic => {
            out.state = WAITS_SIGNATURE.into();
            out.reason = format!(
                "{} is an Empathic repository, and nothing there is pushed without the owner's signature (cake signed-orders --plan-order)",
                w.repo
            );
            return Ok(());
        }
        _ => None,
    };
    // under the declaration, only a wip this pass or an earlier one stood AND re-iced is pushed
    if declared.is_some() {
        let recorded = commit_of(c, &stood_ref(wip));
        if recorded.as_deref() != Some(stood.as_str()) {
            out.state = WAITS_SIGNATURE.into();
            out.reason = format!(
                "the local {wip} is {stood}, and the last stand whose re-ice finished in this clone is {} ({}): under unattended_wip_push only that commit is pushed without a signature, so this push waits for the owner's signed order",
                recorded.as_deref().unwrap_or("none"),
                stood_ref(wip)
            );
            return Ok(());
        }
    }
    let p = crate::wip_push::run(&crate::wip_push::Opts {
        repo: c,
        remote: "origin",
        wip,
        github_repo: &w.repo,
        github: o.github,
        plan_trunk: Some(&trunk),
        apply: o.apply,
        unattended_wip_push: declared,
        // only the commit stood above, over only the commit read in step 1
        expect_source: Some(&stood),
        expect_lease: Some(&origin_tip),
        audit: o.audit,
    });
    match p {
        Ok(p) => {
            if out.backups.is_empty() {
                out.backups = p.backups.clone();
            }
            out.state = match p.state.as_str() {
                "would push" => WOULD_SEND,
                "pushed" => STOOD_PUSHED,
                // origin already holds the stood wip: nothing was stood or sent by this run
                _ => {
                    out.reason = format!("origin's {wip} is already {stood}");
                    NOT_BEHIND
                }
            }
            .into();
            if let Some(d) = declared.filter(|_| p.state == "pushed") {
                // the record of a push no signature covers: repository, branch, old and new commit
                out.reason = format!(
                    "{} {wip}: {} -> {} pushed WITHOUT A SIGNATURE, under this entry's declaration unattended_wip_push = {d:?}",
                    w.repo, p.origin, p.local
                );
            }
            out.unsigned = p.unsigned;
            if let Some(e) = &p.audit_error {
                out.reason = format!("{}; {e}", out.reason);
            }
            Ok(())
        }
        Err(e) => {
            out.state = PUSH_REFUSED.into();
            Err(e)
        }
    }
}
