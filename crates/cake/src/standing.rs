//! `cake stand --all`: stand every wip of a targets file, so a wip that main left behind is moved
//! onto it again without anyone asking. One target at a time, each on its own, holding a lock in
//! the clone's git directory for the whole target (a second run, or `cake watch` beside it, finds
//! the lock and leaves the wip untouched):
//! 1. one fetch in the target's clone, of exactly two branches with explicit refspecs (the
//!    clone's own fetch refspec is not trusted to cover them): the stand (`origin/<trunk>`, the
//!    plan's `[meta] trunk`, else origin's default branch) and origin's wip, whose commit is the
//!    lease of the push in step 6. A dry run fetches too, so it writes objects and those two
//!    remote-tracking refs, and the push's dry run reads GitHub;
//! 2. origin's wip already has the stand and is one commit on it (`cake_core::wip_on_base`):
//!    nothing to do, and it says so; a wip with the stand but more than one commit is flattened
//!    as in step 3, so a wip stays one commit on main. A local wip with commits
//!    origin's wip lacks is never stood here (the flatten would carry them and the push would
//!    publish them unasked), unless its tip is cake's own recorded flatten of what origin holds
//!    (`refs/cake/flat/*`, a stand of an earlier run whose push did not happen). A stand made of
//!    such a stand (the stand moved again before a push) has a source origin never had: when it is
//!    PROVEN to be cake's own for this wip, and to hold only what origin's wip still holds
//!    (`Origins::own_stand`), it is set aside: it stays on a `backup/wip-*` branch, and the stand
//!    is made from origin's wip as it is now. A person's commit, on top of a stand or amended from
//!    one, is not proven and stops the stand; so does an origin wip that was overwritten since,
//!    as the unpushed stand may be the only one that holds what it had. A recorded stand is kept as
//!    it is while neither origin's wip nor the stand has moved (`Origins::unmoved`);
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
use serde::{Deserialize, Serialize};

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
    write_record(w, &serde_json::to_value(o)?)
}

/// The record as it is on disk, if it is there and parses.
pub fn read_record(w: &Wip) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(record_path(w)).ok()?).ok()
}

/// [`record`] for a record already in JSON (a kept record with its skip count updated).
pub fn write_record(w: &Wip, v: &serde_json::Value) -> Result<()> {
    let at = record_path(w);
    let dir = at
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let name = at.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, v.to_string())?;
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

/// Where a stand whose re-ice of a plan.toml finished in a `cake watch` pass is recorded in the
/// clone: the stood commit. Under
/// `unattended_wip_push`, only a wip equal to it is pushed.
fn stood_ref(wip: &str) -> String {
    format!("refs/cake/stood/{wip}")
}

/// The refs that record `commit` as a stand cake made: one below this for each wip it was made for.
fn stood_from(commit: &str) -> String {
    format!("refs/cake/stood-from/{commit}")
}

/// Cake's record that it made `commit` here for `wip`, as a stand of nothing but what origin's
/// `wip` held; it points at origin's wip as it was then. Named by the commit and the wip: any other
/// commit (a person's, on top or amended) has none, and it says nothing of another wip.
fn stood_from_ref(commit: &str, wip: &str) -> String {
    format!("{}/{wip}", stood_from(commit))
}

/// What standing one target did.
#[derive(Debug, Serialize, Deserialize, Clone)]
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
    /// set on a `left-untouched` outcome that says nothing about the wip itself, so the next pass
    /// simply tries again: `lock` (another standing run holds the clone) or `fetch` (the fetch
    /// from origin failed). The page then keeps the snapshot's own rule for the "behind" item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transient: Option<String>,
    /// `cake watch` only: how many passes in a row the stand was skipped, this one included (0,
    /// and absent, when it was not). At [`SKIPS_BEFORE_ATTENTION`] the skip is no longer transient.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skips: u64,
    /// the commit of origin's trunk this stand was made on (or found the wip on): the base the
    /// cake is stood on. Empty when origin's trunk was never read. `cake watch` stands again only
    /// when origin's trunk is not this commit (`stand_base::unmoved`)
    #[serde(default)]
    pub base: String,
    /// a predicted conflict that stopped the stand: each file, with the slices of the cake whose
    /// step changes it (from the target's `cake.lock`; none when there is no lock to read)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<ConflictAt>,
}

/// One file a stand stopped on, and the slices that change it.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct ConflictAt {
    pub file: String,
    pub slices: Vec<String>,
}

/// Each file of the stand's predicted conflicts, with the slices whose step in the target's
/// `cake.lock` changes it (a slice's step is its tree against the tree below it, the lock's base
/// first). A lock that is absent, or whose trees the clone lacks, names no slice.
fn conflicts_at(w: &Wip, r: &cake_core::stand::Report) -> Vec<ConflictAt> {
    let mut files: Vec<String> = r
        .rebase
        .conflicts
        .iter()
        .flat_map(|c| c.files.iter().cloned())
        .collect();
    files.sort();
    files.dedup();
    let lock = std::fs::read_to_string(w.dir.join("cake.lock"))
        .ok()
        .and_then(|t| cake_core::lock::Lock::parse(&t).ok());
    let mut changed: Vec<(String, Vec<String>)> = vec![];
    if let Some(l) = &lock {
        let mut below = l.base.clone();
        for s in &l.steps {
            let names = git(&w.clone, &["diff", "--name-only", &below, &s.tree]).unwrap_or_default();
            changed.push((s.owner.clone(), names.lines().map(String::from).collect()));
            below = s.tree.clone();
        }
    }
    files
        .into_iter()
        .map(|file| ConflictAt {
            slices: changed
                .iter()
                .filter(|(_, names)| names.contains(&file))
                .map(|(owner, _)| owner.clone())
                .collect(),
            file,
        })
        .collect()
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// How many passes in a row `cake watch` may skip a stand (the clone's lock held, origin not
/// reached) before the skip needs the owner like any other stand that did not finish: a lock
/// that is never let go, or a credential or repository that is gone, is not a blip.
pub const SKIPS_BEFORE_ATTENTION: u64 = 3;

/// [`Outcome::transient`]: another standing run holds the clone.
pub const TRANSIENT_LOCK: &str = "lock";
/// [`Outcome::transient`]: the fetch from origin failed.
pub const TRANSIENT_FETCH: &str = "fetch";

impl Outcome {
    /// Whether this target needs its owner: it was left untouched, or stood but not finished. A
    /// stand only skipped this time ([`Outcome::transient`]) does not.
    pub fn needs_attention(&self) -> bool {
        self.transient.is_none()
            && [UNTOUCHED, REICE_FAILED, PUSH_REFUSED, STAND_FAILED].contains(&self.state.as_str())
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
pub(crate) fn stand_branch(
    clone: &Path,
    plan: &Path,
    refs: &crate::remote_refs::RemoteRefs<'_, impl Fn(&[&str]) -> Result<String>>,
) -> Result<String> {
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
                None => refs.default_branch()?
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
/// once: an exclusive `flock` on `cake-stand.lock` in the clone's git directory. The kernel holds
/// it for the open file and drops it when the holder exits, however it exits, so there is no
/// stale lock to take over and no gap between creating the file and claiming it. The file itself
/// is never removed (removing it would let a second run lock a new file while a third still waits
/// on the old one); while held it says the holder's pid, for a person reading it, and it is
/// emptied before the lock is let go.
struct Lock(std::fs::File);

/// What [`Lock::take`] found: the lock is this run's, or another run holds it (the words say who).
enum Taken {
    Mine(Lock),
    Held(String),
}

impl Lock {
    fn take(clone: &Path) -> Result<Taken> {
        let dir = git(clone, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let path = Path::new(&dir).join("cake-stand.lock");
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open the lock {}", path.display()))?;
        match f.try_lock() {
            Ok(()) => {
                use std::io::Write;
                // the pid is only for a person reading the file: the flock is the lock
                let _ = f.set_len(0);
                let _ = (&f).write_all(format!("{}\n", std::process::id()).as_bytes());
                Ok(Taken::Mine(Lock(f)))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let pid = std::fs::read_to_string(&path).unwrap_or_default();
                let pid = pid.trim();
                Ok(Taken::Held(format!(
                    "another standing run holds this clone (pid {}, lock {}); the wip is left for it",
                    if pid.is_empty() { "not written yet" } else { pid },
                    path.display()
                )))
            }
            Err(std::fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("lock {}", path.display()))
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // still held here: the pid is cleared before the lock goes with the file
        let _ = self.0.set_len(0);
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
/// put back as they were. `true` when a plan was re-iced, `false` when the entry has no plan.toml
/// (nothing to re-ice).
fn reice(w: &Wip, o: &Opts, stand: &str, tip: &str) -> Result<bool> {
    let plan = w.dir.join("plan.toml");
    if !plan.is_file() {
        return Ok(false);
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
    done.map(|()| true)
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
        transient: None,
        skips: 0,
        base: String::new(),
        conflicts: vec![],
    };
    let done = match Lock::take(&w.clone) {
        Ok(Taken::Mine(_lock)) => attempt(w, o, &mut out),
        Ok(Taken::Held(why)) => {
            out.transient = Some(TRANSIENT_LOCK.into());
            Err(anyhow!("{why}"))
        }
        Err(e) => Err(e),
    };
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

/// What is known of the wip at origin, for telling cake's own stands from a person's commits.
struct Origins<'a> {
    clone: &'a Path,
    wip: &'a str,
    stand_tip: &'a str,
    /// origin's wip now
    tip: &'a str,
}

impl Origins<'_> {
    /// Origin's wip as it was when cake made `commit` for this wip, if cake recorded that.
    fn recorded(&self, commit: &str) -> Option<String> {
        commit_of(self.clone, &stood_from_ref(commit, self.wip))
    }

    /// Origin's wip of the time `commit` was made for this wip, when origin's wip no longer
    /// descends from it: it was overwritten, and `commit` may be all that holds what it had.
    fn overwritten(&self, commit: &str) -> Option<String> {
        self.recorded(commit).filter(|from| !self.is_ancestor(from, self.tip))
    }

    /// Whether `commit` is a stand cake recorded for this wip and nothing has moved since: origin's
    /// wip is still the very commit in the record, and the stand is still below `commit`. Making
    /// it again would only give the same stand another id.
    fn unmoved(&self, commit: &str) -> bool {
        self.recorded(commit).as_deref() == Some(self.tip) && self.is_ancestor(self.stand_tip, commit)
    }

    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        git(self.clone, &["merge-base", "--is-ancestor", a, b]).is_ok()
    }

    /// Whether `commit`'s tree is what cake makes of `ours` and `theirs` with nobody deciding
    /// anything: made again here and compared.
    fn remade(&self, commit: &str, ours: &str, theirs: &str) -> bool {
        let made = cake_core::stand::clean_tree(self.clone, ours, theirs).ok().flatten();
        made.is_some() && made == git(self.clone, &["rev-parse", &format!("{commit}^{{tree}}")]).ok()
    }

    /// Whether `commit` is a stand cake made for this wip that holds nothing but the stand and
    /// what origin's wip still holds. Its message and author prove nothing. Proof is cake's record
    /// of that very commit and wip ([`stood_from_ref`]), pointing at a commit origin's wip still
    /// descends from; or, for a stand with no record at all, the flatten's recorded source
    /// (`refs/cake/flat/*`, which a person's resolved flatten has too), one parent on the stand's
    /// history, the same tree when the merge of the two is made again, and a source that is itself
    /// origin's.
    fn own_stand(&self, commit: &str, depth: usize) -> bool {
        if let Some(from) = self.recorded(commit) {
            return self.is_ancestor(&from, self.tip);
        }
        // recorded for another wip, or by a record that names none: not proven
        if !git(self.clone, &["for-each-ref", &stood_from(commit)]).is_ok_and(|r| r.is_empty()) {
            return false;
        }
        let Some(src) = commit_of(self.clone, &format!("refs/cake/flat/{commit}")) else {
            return false;
        };
        let parents = self.parents(commit);
        let [parent] = parents.as_slice() else {
            return false;
        };
        self.is_ancestor(parent, self.stand_tip)
            && self.remade(commit, &src, parent)
            && self.is_origins(&src, depth)
    }

    /// Whether everything `commit` holds is origin's wip's or the stand's: it is on one of them,
    /// is a stand of such a commit, or is cake's undecided merge of two such (a flatten first
    /// merges the local and the remote wip when they have diverged).
    fn is_origins(&self, commit: &str, depth: usize) -> bool {
        if self.is_ancestor(commit, self.tip) || self.is_ancestor(commit, self.stand_tip) {
            return true;
        }
        // each unpushed stand is made of the one before it: a chain longer than this is left
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let parents = self.parents(commit);
        if let [l, r] = parents.as_slice() {
            return self.is_origins(l, depth) && self.is_origins(r, depth) && self.remade(commit, l, r);
        }
        self.own_stand(commit, depth)
    }

    fn parents(&self, commit: &str) -> Vec<String> {
        git(self.clone, &["rev-list", "--parents", "-n", "1", commit])
            .map(|l| l.split(' ').skip(1).map(String::from).collect())
            .unwrap_or_default()
    }
}

/// How far back a chain of unpushed stands is followed.
const CHAIN: usize = 20;

fn add_reason(out: &mut Outcome, more: Option<&str>) {
    let Some(more) = more else { return };
    if !out.reason.is_empty() {
        out.reason.push_str("; ");
    }
    out.reason.push_str(more);
}

fn attempt(w: &Wip, o: &Opts, out: &mut Outcome) -> Result<()> {
    let (c, wip) = (&w.clone, w.branch.as_str());
    if !wip.starts_with("wip/") || git(c, &["check-ref-format", &format!("refs/heads/{wip}")]).is_err() {
        bail!("`{wip}` is not a wip branch (wip/*): only a wip is stood");
    }
    let plan = w.dir.join("plan.toml");
    let refs = crate::remote_refs::RemoteRefs::new("origin", o.github, |args| git(c, args));
    let trunk = stand_branch(c, &plan, &refs)?;
    out.stand = format!("origin/{trunk}");
    // 0. origin is asked which of the two it has. Not reaching it at all (the network, or a
    // credential or repository that is gone: the watch counts the passes) is a skip; a branch it
    // does not have is a real failure, said as such
    let (wip_ref, trunk_ref) = (format!("refs/heads/{wip}"), format!("refs/heads/{trunk}"));
    let [wip_tip, trunk_tip] = match refs.read([&wip_ref, &trunk_ref]) {
        Ok(h) => h,
        Err(e) => {
            out.transient = Some(TRANSIENT_FETCH.into());
            return Err(e.context("origin could not be read (git ls-remote), so the wip and the stand are unknown this time"));
        }
    };
    if trunk_tip.is_none() {
        bail!("origin has no {trunk}, the stand");
    }
    if wip_tip.is_none() {
        bail!("origin has no {wip}: the first push of a wip is its owner's own (or it was deleted on origin)");
    }
    // 1. one fetch, of the stand and origin's wip only, by explicit refspecs: origin's wip is the
    // lease of the push below
    let fetched = git(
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
    );
    if fetched.is_err() {
        out.transient = Some(TRANSIENT_FETCH.into());
    }
    fetched.context("git fetch of the stand and the wip from origin failed just after origin said it has both, so they would be stale")?;
    let Some(stand_tip) = commit_of(c, &format!("refs/remotes/origin/{trunk}")) else {
        bail!("origin has no {trunk}, the stand");
    };
    let Some(origin_tip) = commit_of(c, &format!("refs/remotes/origin/{wip}")) else {
        bail!("origin has no {wip}: the first push of a wip is its owner's own");
    };
    out.from = origin_tip.clone();
    out.base = stand_tip.clone();
    // 2. origin's wip already has the stand and is one commit on it: nothing to do. A wip that has
    // the stand but carries more than one commit is flattened like a wip that is behind
    // (bobby, 2026-12-15: "make sure that wip is only one commit")
    out.behind = git(c, &["rev-list", "--count", &format!("{origin_tip}..{stand_tip}")])?
        .parse()
        .unwrap_or(0);
    if out.behind == 0 {
        match cake_core::wip_on_base::check(
            c,
            &origin_tip,
            &stand_tip,
            cake_core::wip_on_base::Base::OnOrBelow,
        ) {
            Ok(_) => {
                out.state = NOT_BEHIND.into();
                out.to = origin_tip;
                return Ok(());
            }
            Err(e) => out.reason = format!("{e:#}"),
        }
    }
    // local commits origin never had are not this verb's to publish; a stand cake made in earlier
    // runs of what origin's wip still holds is made again from origin's wip, or kept as it is
    // while nothing has moved (one that carries the wip's own plan is two commits, which the
    // flatten alone would fold again on every run)
    let origins = Origins {
        clone: c,
        wip,
        stand_tip: &stand_tip,
        tip: &origin_tip,
    };
    let (mut kept, mut aside) = (None, None);
    if let Some(local) = commit_of(c, &format!("refs/heads/{wip}")) {
        let extra = unpushed(c, &origin_tip, &stand_tip, &local)?;
        if origins.unmoved(&local) {
            kept = Some(local);
        } else if !extra.is_empty() && origins.own_stand(&local, CHAIN) {
            aside = Some(local);
        } else if !extra.is_empty() {
            let overwritten = origins.overwritten(&local).map(|from| {
                format!(
                    "; it is a stand cake made when origin's {wip} was {from}, and origin's {wip} was overwritten since (it no longer descends from that), so this may be the only stand of what it held"
                )
            });
            bail!(
                "the local {wip} has {} commit(s) origin's {wip} lacks ({}): a stand would carry them and the push would publish them, so the wip is left for its owner to push or drop{}",
                extra.len(),
                extra
                    .iter()
                    .take(3)
                    .map(|s| s.chars().take(12).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(", "),
                overwritten.unwrap_or_default()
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
        set_aside: aside.clone(),
        now: o.now,
    };
    let mut rep = cake_core::stand::report(&opts)?;
    let proven = kept.as_ref().or(aside.as_ref());
    if proven.is_some() && rep.local_tip.as_ref() != proven {
        bail!(
            "the local {wip} moved while it was being read: it is {} now, not the earlier stand that was proven cake's own, so it is left as it is",
            rep.local_tip.as_deref().unwrap_or("gone")
        );
    }
    if proven.is_some() && rep.remote_tip.as_ref() != Some(&origin_tip) {
        bail!(
            "origin's {wip} moved while it was being read: it is {} now, not {origin_tip}, which the local {wip} was proven against, so the local one is left as it is",
            rep.remote_tip.as_deref().unwrap_or("gone")
        );
    }
    if kept.is_some() {
        rep.rebase.noop = true;
    }
    let set_aside = aside.map(|l| {
        format!(
            "the local {wip} was {l}, an unpushed stand cake made of what origin's {wip} still holds: set aside, and the stand is made from origin's {wip}"
        )
    });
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
        out.conflicts = conflicts_at(w, &rep);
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
            add_reason(out, set_aside.as_deref());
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
            // only the commit this stand was making is undone: a wip that is anything else moved
            // by another hand (a commit made after the report, which apply's compare-and-swap
            // refused to overwrite), and that work stays
            let made = rep.rebase.predicted_tip.clone();
            match now {
                Some(now) if Some(&now) == made.as_ref() => {
                    match undo_stand(c, wip, old_local.as_deref(), &now) {
                        Ok(undone) => bail!("{e:#}; {undone}"),
                        Err(not) => {
                            out.state = STAND_FAILED.into();
                            bail!("{e:#}; the wip moved to {now}, and {not}");
                        }
                    }
                }
                // the stand's commit is there, with another hand's work on top: the stand moved
                // the wip and is not undone (that would drop their commit)
                Some(now)
                    if made
                        .as_deref()
                        .is_some_and(|m| git(c, &["merge-base", "--is-ancestor", m, &now]).is_ok()) =>
                {
                    out.state = STAND_FAILED.into();
                    bail!(
                        "{e:#}; the stand moved {wip} to {}, and another hand committed on top of it ({now}): the stand was NOT undone, since that would drop their commit; {wip} is left as it is, and the old tip is on the backups",
                        made.as_deref().unwrap_or_default()
                    );
                }
                now => bail!(
                    "{e:#}; {wip} moved while it was being stood: it is {} now, neither {} (its tip before the stand) nor {} (the commit the stand was making), so another hand moved it and it is left as it is; any backups stay",
                    now.as_deref().unwrap_or("gone"),
                    old_local.as_deref().unwrap_or("no local wip"),
                    made.as_deref().unwrap_or("unknown")
                ),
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
        // recorded, so a later run can tell this commit from a person's. Only for a stand of what
        // origin's wip holds. A failure here only means that run has to prove it by making it again
        if origins.is_origins(&rep.rebase.source_tip, CHAIN) {
            let _ = git(c, &["update-ref", &stood_from_ref(&a.new_tip, wip), &origin_tip]);
        }
        // 5. the re-ice; failed, the stand is undone when that is safe
        let reiced = match reice(w, o, &out.stand, &a.new_tip) {
            Ok(r) => r,
            Err(e) => {
                out.state = REICE_FAILED.into();
                let undo = undo_stand(c, wip, old_local.as_deref(), &a.new_tip).unwrap_or_else(|n| n);
                bail!("{e:#}; {undo}");
            }
        };
        stood = a.new_tip.clone();
        // the stand and a real re-ice both finished in `cake watch`'s own pass: recorded in the
        // clone, for its unattended push below. `cake stand --all` (any targets file) and an
        // entry with no plan.toml (nothing was re-iced) record nothing. A failure here only means
        // a declared push waits for the signature below
        if o.unattended && reiced {
            let _ = git(c, &["update-ref", &stood_ref(wip), &stood]);
        }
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
            add_reason(out, set_aside.as_deref());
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
        push_policy: None,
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
            if let Some(w) = &p.readback_warning {
                out.reason = format!("{}; {w}", out.reason);
            }
            add_reason(out, set_aside.as_deref());
            Ok(())
        }
        Err(e) => {
            out.state = PUSH_REFUSED.into();
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Lock, Taken};

    #[test]
    fn standing_default_branch_uses_rest() {
        use crate::remote_refs::tests::{Fixture, REPO};

        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/main", sha);
        });
        let refs = crate::remote_refs::RemoteRefs::new("origin", &test.github, |args| {
            super::git(test.path(), args)
        });
        assert_eq!(
            super::stand_branch(test.path(), &test.path().join("no-plan"), &refs).unwrap(),
            "main"
        );
    }

    #[test]
    fn standing_checks_both_refs_with_rest() {
        use crate::remote_refs::tests::{Fixture, REPO};

        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/main", sha);
            fake.set_ref(REPO, "refs/heads/wip/topic-extra", sha);
        });
        let wip: super::Wip = serde_json::from_value(serde_json::json!({
            "repo": REPO,
            "clone": test.path(),
            "branch": "wip/topic",
            "dir": test.path(),
        }))
        .unwrap();
        let opts = super::Opts {
            cake: "cake",
            github: &test.github,
            apply: false,
            now: 0,
            unattended: false,
            audit: None,
        };
        let result = super::stand_target(&wip, &opts);
        assert_eq!(result.stand, "origin/main");
        assert!(
            result.reason.starts_with("origin has no wip/topic:"),
            "{}",
            result.reason
        );
        assert!(result.transient.is_none());

        test.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);
        test.git(&[
            "remote",
            "set-url",
            "origin",
            "git@github.com:example/unreadable.git",
        ]);
        let result = super::stand_target(&wip, &opts);
        assert_eq!(result.transient.as_deref(), Some(super::TRANSIENT_FETCH));
        assert!(
            result.reason.starts_with("origin could not be read"),
            "{}",
            result.reason
        );
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(d.path())
            .status()
            .unwrap()
            .success();
        assert!(ok);
        d
    }

    fn mine(t: Taken) -> Lock {
        match t {
            Taken::Mine(l) => l,
            Taken::Held(why) => panic!("held: {why}"),
        }
    }

    /// One run holds the clone; a second (its own open file, as another process has) finds it
    /// held, and takes it once the first lets go. The file is never removed, so a run waiting on
    /// it and a later one lock the same file.
    #[test]
    fn one_run_holds_the_clone_and_the_next_takes_it_after() {
        let d = repo();
        let path = d.path().join(".git/cake-stand.lock");
        let first = mine(Lock::take(d.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{}\n", std::process::id()),
            "the holder's pid, for a person reading the file"
        );
        match Lock::take(d.path()).unwrap() {
            Taken::Held(why) => {
                assert!(why.contains("another standing run") && why.contains(&std::process::id().to_string()), "{why}")
            }
            Taken::Mine(_) => panic!("two runs held the clone at once"),
        }
        drop(first);
        assert!(path.exists(), "the lock file stays");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "", "its pid is cleared");
        let _second = mine(Lock::take(d.path()).unwrap());
    }

    /// A lock file nobody holds is free, whatever it says: an empty one (a reader between create
    /// and write), a pid that is gone, or a pid that is running (a reused pid). Only the flock
    /// counts, so there is nothing to take over and no race in taking it over.
    #[test]
    fn a_lock_file_nobody_holds_is_free_whatever_it_says() {
        for text in ["", "999999999\n", &format!("{}\n", std::process::id()), "garbage"] {
            let d = repo();
            std::fs::write(d.path().join(".git/cake-stand.lock"), text).unwrap();
            let _l = mine(Lock::take(d.path()).unwrap());
        }
    }

    /// A lock another holder has (here a plain flock on the file, as a run in another process
    /// has) is held, and dropping a run that never had it removes and clears nothing.
    #[test]
    fn a_lock_held_elsewhere_is_left_and_untouched() {
        let d = repo();
        let path = d.path().join(".git/cake-stand.lock");
        std::fs::write(&path, "4242\n").unwrap();
        let other = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        other.lock().unwrap();
        match Lock::take(d.path()).unwrap() {
            Taken::Held(why) => assert!(why.contains("pid 4242"), "{why}"),
            Taken::Mine(_) => panic!("took a held lock"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "4242\n", "the holder's file is as it was");
        other.unlock().unwrap();
        let _l = mine(Lock::take(d.path()).unwrap());
    }
}
