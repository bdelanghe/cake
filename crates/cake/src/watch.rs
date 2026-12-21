//! `cake watch`: serve every wip branch that moved, so nobody has to ask. For each wip in the
//! targets file it fetches the branch and, when its head is not the one last served:
//! 1. `cake sync --apply` onto the trunk: slices the trunk already has leave the plan (once the
//!    author has rebased the wip; these steps never rewrite it; only a stand does, below);
//! 2. `cake ice` on the new head: a plan that no longer cuts the wip is reported, nothing is sent;
//! 3. a pinned slice whose tree moved is unpinned: changed content goes back to planning (on
//!    Empathic its people are unrequested; the PR stays ready) until it is pinned again;
//! 4. `cake bake --apply`, gated by the plan's `[meta] gate` and the wip's `checks` when it has one: a slice that does
//!    not build is reported, nothing is sent;
//! 5. each slice branch (stack/*, pr/*, cake/* only) is pushed with a lease on what was there
//!    when the pass began (read before the bake, so a push made while it builds is not overwritten);
//! 6. `cake serve pr --update --derived-only` through gh, with `--intents` when the cake's
//!    directory has an `intents.json` or the wip has `cake/live/intents.json` (a slice with no
//!    intent, from its cycle node or a qualifier
//!    record on its files, is held back and named, the rest are served); the head is recorded as
//!    served.
//!
//! With `--land` it then runs `cake land --apply`, which lands only pinned, ready, green slices.
//! A wip with `push_wip = true` (off by default) first has the clone's stood wip pushed to origin
//! by `cake stand --push`'s steps (`crate::wip_push`); a refused push serves nothing. When
//! someone else moved origin's wip after the stand (or the clone's wip is behind origin's), the
//! push is skipped and said so, and the pass serves what origin holds, pushing no wip. After a
//! push, a later failure in the pass says origin's wip was already moved, from what to what.
//! Never for empathic/*. A run is one pass: launchd (or the lander) starts it.
//!
//! An entry with `stand = true` is stood first, before anything above: the pass's own fetch sees
//! that main moved, and `standing::stand_target` (the one function `cake stand --all` runs) moves
//! the wip onto it, re-ices and pushes the wip, leased. Its outcome is kept beside the plan
//! (`standing::RECORD`, overwritten each pass) for the attention page. A stand that does not
//! finish leaves the wip as it was, is named in the pass's detail, and the pass still serves what
//! it can. An entry with `serve = false`, and any Empathic entry, is stand-only: no slice branch
//! is pushed, no PR opened or edited, nothing landed; an Empathic wip is stood in its clone and
//! never pushed (it waits for the owner's signed order).
//!
//! Every cake the serving steps start (1 to 6, and land) gets the targets file it was given as
//! `$CAKE_TARGETS` (absolute), so a child reads the same declarations as the watch that started
//! it, whatever the caller's shell set. The stand's own re-ice (`standing.rs`) keeps the watch's
//! environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize)]
pub struct Wip {
    /// `owner/name` on GitHub
    pub repo: String,
    /// a clone of it (its `origin` is the repo)
    pub clone: PathBuf,
    /// the wip branch, e.g. `wip/artificial-viewer`
    pub branch: String,
    /// the cake's directory: `plan.toml`, `cake.lock`, `cake.pins`
    pub dir: PathBuf,
    /// stand the wip on its trunk at the start of every pass (`standing.rs`); off when absent
    #[serde(default)]
    pub stand: bool,
    /// serve its slices (the steps above); `false` makes the entry stand-only. On when absent
    #[serde(default = "on")]
    pub serve: bool,
    /// Empathic only: the one branch cake may push there WITHOUT A SIGNATURE, after a stand and
    /// re-ice in a watch pass, e.g. `"wip/bdelanghe"`. Absent, never (docs/signing.md,
    /// "Unattended wip push"); `cake stand --push` and `cake stand --all` ignore it.
    #[serde(default)]
    pub unattended_wip_push: Option<String>,
    /// where `cake watch` writes this wip's stand record, and where `cake serve ui` reads it;
    /// `<dir>/stand.json` when absent. Setting it alone never stands the wip
    #[serde(default)]
    pub stand_record: Option<PathBuf>,
    /// opt in: push the clone's stood wip to origin first, by `cake stand --push`'s steps
    /// (`crate::wip_push`: leased, over a kept commit, never a trunk, never Empathic). Off by
    /// default: watch serves what origin holds and pushes no wip.
    #[serde(default)]
    pub push_wip: bool,
    /// quick checks (formatters, linters; never a build), run in every slice's own tree before
    /// anything is pushed, after the plan's `[meta] gate`: a shell command, or a check scoped to
    /// the slice's files or lines (`cake_core::gate`). Checks verify and never write. The first to
    /// fail stops the cut, names the slice and the command, and pushes nothing. None when absent.
    #[serde(default)]
    pub checks: Vec<cake_core::gate::Declared>,
    /// `cake watch --no-gate`: this pass runs no gate and no checks (it says so in each outcome)
    #[serde(skip)]
    pub no_gate: bool,
}

fn on() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct Targets {
    #[serde(rename = "wip", default)]
    pub wips: Vec<Wip>,
    /// where Changeling is, for the shop's links (`cake serve ui`); unset, they are not drawn
    #[serde(default)]
    pub changeling: Option<String>,
}

/// What one pass did for one wip.
#[derive(Debug, Serialize)]
pub struct Outcome {
    pub branch: String,
    pub head: String,
    /// `unchanged`, `no-plan`, `not-iced`, `not-built`, `served`, `stand-only`, `not-served`,
    /// `failed`
    pub state: String,
    pub detail: String,
    /// what the stand at the start of the pass did, for an entry with `stand = true`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stand: Option<crate::standing::Outcome>,
}

/// Variables a cake this watch starts gets back: where the account's state lives and the stand-ins
/// and targets this watch was started with. No token, no `GIT_*`, no `PATH`.
const WATCH_PASS: &[&str] = &[
    "HOME", "USER", "XDG_STATE_HOME", "RUNS_DIR", "SSH_AUTH_SOCK", "CHITIN_STATE_DIR", "CAKE_CHITIN", "CAKE_GH",
    "CAKE_GITHUB", "CAKE_LAND_REMOTE", "CAKE_TARGETS", "CAKE_MIRRORS", "CAKE_NAMES_DIR", "CAKE_HEAD_BAKERS",
    "CAKE_VOID_APPROVALS", "CAKE_HUB_KEY_FILE", "CAKE_HUB_KEY",
];

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<String> {
    run_env(dir, prog, args, &[])
}

/// [`run`] of the pinned git for a call that reaches `origin` (fetch, push, ls-remote): the
/// transport git, named by the caller.
fn run_remote(dir: &Path, args: &[&str]) -> Result<String> {
    finish(cake_core::pinned_tools::account_transport_git()?, dir, "git", args, &[])
}

fn run_env(dir: &Path, prog: &str, args: &[&str], env: &[(&str, &Path)]) -> Result<String> {
    // `git` is the pinned local git (a call that reaches a remote goes through `run_remote`); anything else is this
    // cake run again (`cake_self_or_stand_in`: the stand-in named is honoured in test builds only),
    // given WATCH_PASS back
    let cmd = if prog == "git" {
        cake_core::pinned_tools::account_git()?
    } else {
        cake_core::pinned_tools::cake_self_or_stand_in(prog, WATCH_PASS)?
    };
    finish(cmd, dir, prog, args, env)
}

fn finish(mut cmd: std::process::Command, dir: &Path, prog: &str, args: &[&str], env: &[(&str, &Path)]) -> Result<String> {
    let o = cmd
        .current_dir(dir)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .with_context(|| format!("run {prog}"))?;
    if !o.status.success() {
        bail!(
            "{}{}",
            String::from_utf8_lossy(&o.stderr).trim(),
            String::from_utf8_lossy(&o.stdout).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The slice branches (stack/*, pr/*, cake/*) on `origin` and their heads, read once before a
/// pass bakes: the lease each push holds. Read at push time, a lease covers nothing.
pub(crate) fn slice_heads(dir: &Path) -> Result<BTreeMap<String, String>> {
    let out = run_remote(
        dir,
        &[
            "ls-remote",
            "origin",
            "refs/heads/stack/*",
            "refs/heads/pr/*",
            "refs/heads/cake/*",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let (sha, r) = l.split_once('\t')?;
            Some((r.strip_prefix("refs/heads/")?.to_string(), sha.to_string()))
        })
        .collect())
}

fn served_file(state: &Path, w: &Wip) -> PathBuf {
    let name: String = format!("{}#{}", w.repo, w.branch)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    state.join(format!("{name}.served"))
}

/// One pass over every wip of `t`, read from the file `targets` (absolute: each cake started
/// here gets it as `$CAKE_TARGETS`).
pub fn watch_once(
    cake: &str,
    t: &Targets,
    targets: &Path,
    state: &Path,
    land: bool,
) -> Result<Vec<Outcome>> {
    std::fs::create_dir_all(state)?;
    let mut out = vec![];
    for w in &t.wips {
        // first the stand, so what is served below is the stood wip
        let stood = w.stand.then(|| stand(cake, w, state));
        // by name or by where origin points, as `cake stand --all` decides it; unreadable counts as empathic
        let empathic = crate::standing::is_empathic(w).unwrap_or(true);
        let not_served = |state: &str, head: &str, why: &str| Outcome {
            branch: w.branch.clone(),
            head: head.into(),
            state: state.into(),
            detail: why.into(),
            stand: None,
        };
        let mut o = match &stood {
            // stand-only: nothing is served, opened or landed
            Some(s) if !w.serve || empathic => not_served(
                if s.needs_attention() { "failed" } else { "stand-only" },
                s.to.as_str(),
                if empathic {
                    "not served: empathic is never served by watch"
                } else {
                    "not served (serve = false)"
                },
            ),
            None if !w.serve => not_served(
                "not-served",
                "",
                "serve = false and stand is off: nothing to do",
            ),
            _ => match one(cake, w, targets, state, land) {
                Ok(o) => o,
                Err(e) => not_served("failed", "", &format!("{e:#}")),
            },
        };
        if let Some(s) = &stood {
            if let Some(why) = &s.transient {
                // nothing is known about the wip: no attention item, the next pass tries again
                let cause = if why == crate::standing::TRANSIENT_LOCK {
                    "another standing run holds the clone"
                } else {
                    "the fetch from origin failed"
                };
                o.detail = format!(
                    "the stand was skipped this pass ({cause}) and is tried again next pass: {}; {}",
                    s.line(),
                    o.detail
                );
            } else if s.needs_attention() {
                o.detail = format!("the stand did not finish: {}; {}", s.line(), o.detail);
            } else if s.state != crate::standing::NOT_BEHIND {
                o.detail = format!("{}; {}", s.line(), o.detail);
            }
        }
        o.stand = stood;
        out.push(o);
    }
    Ok(out)
}

/// The stand at the start of a pass, applied, through the one function `cake stand --all` runs;
/// its outcome becomes the target's stand record.
fn stand(cake: &str, w: &Wip, state: &Path) -> crate::standing::Outcome {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let audit = state.join(crate::standing::AUDIT);
    let mut o = crate::standing::stand_target(
        w,
        &crate::standing::Opts {
            cake,
            github: "gh",
            apply: true,
            now,
            // the one caller that honours an entry's `unattended_wip_push`
            unattended: true,
            audit: Some(&audit),
        },
    );
    // a skipped stand (the lock held, origin not reached) keeps the last real record, so a stand
    // that failed or conflicted before stays the one the page reads; only its skip count moves.
    // After SKIPS_BEFORE_ATTENTION passes in a row the skip is a failure of its own
    let prev = crate::standing::read_record(w);
    let mut keep = None;
    if o.transient.is_some() {
        o.skips = prev.as_ref().and_then(|p| p["skips"].as_u64()).unwrap_or(0) + 1;
        if o.skips >= crate::standing::SKIPS_BEFORE_ATTENTION {
            o.transient = None;
            o.reason = format!(
                "{}; the stand was skipped {} passes in a row, so this is not a blip",
                o.reason, o.skips
            );
        } else if let Some(mut p) = prev {
            p["skips"] = o.skips.into();
            p["last_skip"] = o.reason.clone().into();
            keep = Some(p);
        }
    }
    let written = match &keep {
        Some(p) => crate::standing::write_record(w, p),
        None => crate::standing::record(w, &o),
    };
    if let Err(e) = written {
        o.reason = format!("{} (the stand record was not written: {e:#})", o.reason);
    }
    o
}

fn one(cake: &str, w: &Wip, targets: &Path, state: &Path, land: bool) -> Result<Outcome> {
    // GitHub names a repository without regard to case: `Empathic/x` is empathic's too
    if crate::standing::is_empathic(w)? {
        bail!(
            "{}: empathic is never watched (its PRs are Bobby's)",
            w.repo
        );
    }
    // 0. opted in (`push_wip`): the stood wip goes to origin first, so the pass serves it. Unsigned,
    // so only by cake stand --push's steps, which refuse Empathic too; refused, nothing is served.
    // When someone else moved origin's wip after the stand, the push is skipped, not failed: the
    // pass serves what origin holds, as it would without push_wip, and pushes no wip.
    let mut note = None;
    let mut moved_by_us = None;
    if w.push_wip {
        if let Some(why) = stale_stand(&w.clone, &w.branch)? {
            note = Some(format!("push_wip skipped, nothing pushed: {why}"));
        } else {
            // the plan's trunk is a trunk too, when there is a plan to read it from
            let plan_trunk = std::fs::read_to_string(w.dir.join("plan.toml"))
                .ok()
                .and_then(|t| cake_core::cut::Cut::parse(&t).ok())
                .map(|c| c.trunk().to_string());
            let p = crate::wip_push::run(&crate::wip_push::Opts {
                repo: &w.clone,
                remote: "origin",
                wip: &w.branch,
                github_repo: &w.repo,
                github: "gh",
                plan_trunk: plan_trunk.as_deref(),
                apply: true,
                unattended_wip_push: None,
                expect_source: None,
                expect_lease: None,
                audit: None,
                push_policy: None,
            })
            .with_context(|| {
                format!(
                    "{}: push_wip is on and the wip was not pushed, so nothing was served",
                    w.branch
                )
            })?;
            if p.state == "pushed" {
                note = Some(format!(
                    "pushed the wip {} -> {} (lease on it; kept on {}): {}",
                    p.origin,
                    p.local,
                    p.backups.join(", "),
                    p.command
                ));
                moved_by_us = Some((p.origin, p.local));
            }
        }
    }
    let done = serve_pass(cake, w, targets, state, land);
    let (head, st, detail) = match (done, moved_by_us) {
        (Ok(d), _) => d,
        // origin's wip is not where it was before this pass: whoever reads the failure must know
        (Err(e), Some((a, b))) => {
            return Err(e.context(format!(
                "origin's {} was already moved from {a} to {b} by this pass's push_wip, and stays there",
                w.branch
            )));
        }
        (Err(e), None) => return Err(e),
    };
    Ok(Outcome {
        branch: w.branch.clone(),
        head,
        state: st,
        detail: match note {
            Some(n) => format!("{n}; {detail}"),
            None => detail,
        },
        stand: None,
    })
}

/// Why the clone's stood wip must not go to origin now, when someone else moved origin's wip
/// after the stand: origin holds something other than what the clone last fetched; or the clone's
/// wip is behind origin's; or origin's commit is kept on no `backup/wip-*` branch and is not in the
/// clone's wip, so the push would throw away commits nobody kept. `None`: go on to the push, whose
/// own checks still hold.
fn stale_stand(c: &Path, b: &str) -> Result<Option<String>> {
    let full = format!("refs/heads/{b}");
    let now = run_remote(c, &["ls-remote", "origin", &full])?
        .lines()
        .find_map(|l| {
            let (sha, r) = l.split_once('\t')?;
            (r == full).then(|| sha.to_string())
        });
    let commit = |r: &str| {
        run(c, "git", &["rev-parse", "-q", "--verify", &format!("{r}^{{commit}}")])
            .ok()
            .map(|s| s.trim().to_string())
    };
    let (Some(now), Some(seen), Some(local)) = (
        now,
        commit(&format!("refs/remotes/origin/{b}")),
        commit(&full),
    ) else {
        // a wip origin or the clone lacks: the push's own checks refuse it
        return Ok(None);
    };
    let ancestor = |x: &str, y: &str| {
        cake_core::pinned_tools::account_git()
            .and_then(|mut g| {
                g.arg("-C")
                    .arg(c)
                    .args(["merge-base", "--is-ancestor", x, y])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map_err(Into::into)
            })
            .is_ok_and(|s| s.success())
    };
    if now != seen {
        return Ok(Some(format!(
            "origin's {b} is at {now}, not at {seen} as the clone last fetched it: someone pushed after the stand"
        )));
    }
    if local != now && ancestor(&local, &now) {
        return Ok(Some(format!(
            "the clone's {b} ({local}) is behind origin's ({now})"
        )));
    }
    let kept = run(
        c,
        "git",
        &[
            "for-each-ref",
            "--points-at",
            &now,
            "--format=%(refname:short)",
            "refs/heads/backup/",
        ],
    )?
    .lines()
    .any(|l| l.starts_with("backup/wip-"));
    if !kept && local != now && !ancestor(&now, &local) {
        return Ok(Some(format!(
            "origin's {b} ({now}) is kept on no backup/wip-* branch and is not in the clone's {b} ({local}): it moved after the stand, and pushing would drop it. Stand again to push"
        )));
    }
    Ok(None)
}

/// Steps 1 to 6 of a pass, after any wip push: the head served, the state and its detail.
fn serve_pass(
    cake: &str,
    w: &Wip,
    targets: &Path,
    state: &Path,
    land: bool,
) -> Result<(String, String, String)> {
    let outcome = |head: &str, state: &str, detail: String| -> (String, String, String) {
        (head.to_string(), state.to_string(), detail)
    };
    let c = &w.clone;
    // The wip's head is read from a ref only this fetch writes, never from FETCH_HEAD: the clone
    // is shared with the standing fetch, the box fetch and anyone's own `git fetch`, and whichever
    // ran last owns FETCH_HEAD, so a fetch beside this pass could hand it another branch's commit.
    let seen = format!("refs/cake/watch/{}", w.branch);
    run_remote(c, &cake_core::git_guard::fetch(&["-q", "origin", &format!("+refs/heads/{}:{seen}", w.branch)]))?;
    let head = run(c, "git", &["rev-parse", "--verify", "-q", &format!("{seen}^{{commit}}")])?
        .trim()
        .to_string();
    let served = served_file(state, w);
    if std::fs::read_to_string(&served).unwrap_or_default().trim() == head {
        return Ok(outcome(&head, "unchanged", "already served".into()));
    }
    let plan = w.dir.join("plan.toml");
    if !plan.is_file() {
        return Ok(outcome(
            &head,
            "no-plan",
            format!("{} has no plan at {}", w.branch, plan.display()),
        ));
    }
    let text = std::fs::read_to_string(&plan)?;
    let cut = cake_core::cut::Cut::load(&text)?;
    let trunk = cut.trunk().to_string();
    run_remote(c, &cake_core::git_guard::fetch(&["-q", "origin", &trunk]))?;
    let s = |p: &Path| p.to_string_lossy().to_string();
    let (lock, pins) = (s(&w.dir.join("cake.lock")), s(&w.dir.join("cake.pins")));
    let common = [
        "--plan".to_string(),
        s(&plan),
        "--lock".into(),
        lock.clone(),
        "--pins".into(),
        pins.clone(),
        "--wip".into(),
        head.clone(),
    ];
    let with = |verb: &[&str]| -> Vec<String> {
        verb.iter()
            .map(|x| x.to_string())
            .chain(common.iter().cloned())
            .collect()
    };
    // each cake started here reads the declarations this watch read
    let call = |v: Vec<String>| -> Result<String> {
        let a: Vec<&str> = v.iter().map(String::as_str).collect();
        run_env(c, cake, &a, &[("CAKE_TARGETS", targets)])
    };
    // the lease for step 5: what the slice branches are before anything is baked
    let leases = slice_heads(c)?;
    // 1. what landed leaves the plan (only once the wip is rebased)
    if std::path::Path::new(&lock).is_file() {
        call(with(&[
            "sync",
            "--apply",
            "--onto",
            &format!("origin/{trunk}"),
        ]))?;
    }
    // a slice whose number changed keeps its branch, and so its PR
    let refs = run_remote(c, &["ls-remote", "--heads", "origin"])?;
    let branches: Vec<String> = refs
        .lines()
        .filter_map(|l| l.split_once("refs/heads/").map(|(_, b)| b.to_string()))
        .collect();
    if let Some(kept) = crate::heads::keep(&std::fs::read_to_string(&plan)?, &branches)? {
        std::fs::write(&plan, kept)?;
    }
    // 2. the plan must still cut the wip
    if let Err(e) = call(with(&["ice"])) {
        return Ok(outcome(&head, "not-iced", format!("{e:#}")));
    }
    // 3. a pinned slice whose tree moved goes back to planning
    let l = cake_core::lock::Lock::parse(&std::fs::read_to_string(&lock)?)?;
    let mut p = cake_core::pins::Pins::load(&pins)?;
    let moved: Vec<String> = p
        .pins
        .iter()
        .filter(|x| {
            !l.steps
                .iter()
                .any(|s| s.owner == x.slice && s.tree == x.tree)
        })
        .map(|x| x.slice.clone())
        .collect();
    for m in &moved {
        p.unpin(m);
    }
    p.save(&pins)?;
    // 4. bake, gated by the plan's gate and this wip's checks (one command per line), each run in
    // the slice's own tree; one that fails stops the bake before anything is written or pushed
    let mut gate_cmds: Vec<String> = vec![];
    if let Some(g) = &cut.meta.gate {
        gate_cmds.push(g.clone());
    }
    gate_cmds.extend(w.checks.iter().map(cake_core::gate::Declared::line));
    let gate_cmds = gate_cmds.join("\n");
    let mut bake = vec!["bake", "--apply", "--json"];
    if w.no_gate {
        if !gate_cmds.is_empty() {
            cake_core::redacted_eprintln!("{}: --no-gate: the gate and checks are skipped", w.branch);
        }
    } else if !gate_cmds.is_empty() {
        bake.extend(["--gate-cmd", &gate_cmds]);
    }
    let baked: Value = match call(with(&bake)) {
        Ok(j) => serde_json::from_str(&j)?,
        Err(e) => return Ok(outcome(&head, "not-built", format!("{e:#}"))),
    };
    // 5. push each slice branch, with a lease on what was there when the pass began; never the
    // trunk, which is read from GitHub first (as the serve below reads it, through gh): unread,
    // nothing is pushed
    // a rule with an allow list (policy/push.toml): the slice pushes are leased, none of its acts
    let push_policy = crate::push_policy::Policy::compiled()?;
    crate::push_policy::refuse("watch", &push_policy, &[w.repo.as_str()], None, None)?;
    let default = cake_gh::client::default_branch("gh", &w.repo)?;
    let trunks = cake_core::trunk::trunks(c, "origin", &trunk, &default)?;
    for b in baked["branches"].as_array().into_iter().flatten() {
        let branch = b["branch"].as_str().unwrap_or("");
        if !["stack/", "pr/", "cake/"]
            .iter()
            .any(|p| branch.starts_with(p))
        {
            bail!("{branch}: not a slice branch (stack/*, pr/*, cake/*); nothing pushed");
        }
        // absent then: the push must not find one now
        let lease = leases.get(branch).map(String::as_str).unwrap_or("");
        let push = cake_core::trunk::named_push_args(
            "watch",
            &cake_core::trunk::Push {
                remote: "origin",
                branch,
                lease,
                source: &format!("refs/heads/{branch}"),
            },
            &trunks,
        )?;
        run_remote(c, &push.iter().map(String::as_str).collect::<Vec<_>>())?;
    }
    // 6. serve; then, asked to, land what is ready. The slice-to-cycle map (`intents.json` in the
    // cake's directory, else `cake/live/intents.json` in the wip being served) gives each slice its
    // intent from its cycle node.
    let mut intents = s(&w.dir.join("intents.json"));
    if !Path::new(&intents).is_file() {
        if let Ok(map) = run(c, "git", &["show", &format!("{head}:cake/live/intents.json")]) {
            let at = served_file(state, w).with_extension("intents.json");
            std::fs::write(&at, map)?;
            intents = s(&at);
        }
    }
    let mut serve = vec![
        "serve",
        "pr",
        "--github-repo",
        &w.repo,
        "--github",
        "gh",
        "--update",
        "--derived-only",
    ];
    if Path::new(&intents).is_file() {
        serve.extend(["--intents", &intents]);
    }
    call(with(&serve))?;
    let mut detail = format!("served {}", w.repo);
    if !moved.is_empty() {
        detail += &format!("; unpinned (content moved): {}", moved.join(", "));
    }
    if land {
        let l = call(with(&[
            "land",
            "--github-repo",
            &w.repo,
            "--github",
            "gh",
            "--apply",
        ]))?;
        detail += &format!("; land: {}", l.trim().lines().last().unwrap_or(""));
    }
    std::fs::write(&served, &head)?;
    Ok(outcome(&head, "served", detail))
}
