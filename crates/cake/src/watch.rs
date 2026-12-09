//! `cake watch`: serve every wip branch that moved, so nobody has to ask. For each wip in the
//! targets file it fetches the branch and, when its head is not the one last served:
//! 1. `cake sync --apply` onto the trunk: slices the trunk already has leave the plan (once the
//!    author has rebased the wip; `watch` never rewrites it; only `cake stand --apply` does);
//! 2. `cake ice` on the new head: a plan that no longer cuts the wip is reported, nothing is sent;
//! 3. a pinned slice whose tree moved is unpinned: changed content goes back to planning (its PR
//!    to draft) until it is pinned again;
//! 4. `cake bake --apply`, gated by the plan's `[meta] gate` when it has one: a slice that does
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
//! Never for empathic/*. A run is one pass: launchd (or the lander) starts it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    /// `unchanged`, `no-plan`, `not-iced`, `not-built`, `served`, `failed`
    pub state: String,
    pub detail: String,
}

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(prog)
        .current_dir(dir)
        .args(args)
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
    let out = run(
        dir,
        "git",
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

/// One pass over every wip.
pub fn watch_once(cake: &str, t: &Targets, state: &Path, land: bool) -> Result<Vec<Outcome>> {
    std::fs::create_dir_all(state)?;
    let mut out = vec![];
    for w in &t.wips {
        let o = match one(cake, w, state, land) {
            Ok(o) => o,
            Err(e) => Outcome {
                branch: w.branch.clone(),
                head: String::new(),
                state: "failed".into(),
                detail: format!("{e:#}"),
            },
        };
        out.push(o);
    }
    Ok(out)
}

fn one(cake: &str, w: &Wip, state: &Path, land: bool) -> Result<Outcome> {
    // GitHub names a repository without regard to case: `Empathic/x` is empathic's too
    if cake_sign::repo_name(&w.repo)?.starts_with("empathic/") {
        bail!(
            "{}: empathic is never watched (its PRs are Bobby's)",
            w.repo
        );
    }
    let outcome = |head: &str, state: &str, detail: String| Outcome {
        branch: w.branch.clone(),
        head: head.into(),
        state: state.into(),
        detail,
    };
    let c = &w.clone;
    run(c, "git", &["fetch", "-q", "origin", &w.branch])?;
    let head = run(c, "git", &["rev-parse", "FETCH_HEAD"])?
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
    let cut = cake_core::cut::Cut::parse(&text)?;
    let trunk = cut.trunk().to_string();
    run(c, "git", &["fetch", "-q", "origin", &trunk])?;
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
    let call = |v: Vec<String>| -> Result<String> {
        let a: Vec<&str> = v.iter().map(String::as_str).collect();
        run(c, cake, &a)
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
    let refs = run(c, "git", &["ls-remote", "--heads", "origin"])?;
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
    // 4. bake, gated by the plan's gate
    let mut bake = vec!["bake", "--apply", "--json"];
    if cut.meta.gate.is_some() {
        bake.push("--gate");
    }
    let baked: Value = match call(with(&bake)) {
        Ok(j) => serde_json::from_str(&j)?,
        Err(e) => return Ok(outcome(&head, "not-built", format!("{e:#}"))),
    };
    // 5. push each slice branch, with a lease on what was there when the pass began; never the
    // trunk, which is read from GitHub first (as the serve below reads it, through gh): unread,
    // nothing is pushed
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
        let push = cake_core::trunk::push_args(
            "watch",
            &cake_core::trunk::Push {
                remote: "origin",
                branch,
                lease,
                source: &format!("refs/heads/{branch}"),
            },
            &trunks,
        )?;
        run(c, "git", &push.iter().map(String::as_str).collect::<Vec<_>>())?;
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
