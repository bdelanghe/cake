//! A slice's Cargo workspace, derived for the slice. A cut gives the root `Cargo.toml` and
//! `Cargo.lock` whole to one slice, so every other slice's workspace names crates it does not have
//! and cargo cannot load it. For each slice tree with a root `[workspace]`:
//! - `members` keeps the entries whose crate is in the tree (a glob entry is kept as written);
//! - `Cargo.lock` is the wip's, pruned by cargo (`cargo metadata --offline`) to what those members
//!   use, so no version moves and the result is a function of the tree and the wip;
//! - the workspace must then load (`cargo metadata --offline --locked`), or the slice is refused;
//! - optionally the plan's gate (`[meta] gate`, a shell command per line) runs in the slice's tree, with or
//!   without a Cargo workspace (a tree with none is only gated).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::tree::git;

/// What happened to one slice tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Derived {
    pub tree: String,
    /// members dropped because their crate is not in the slice
    pub dropped: Vec<String>,
    pub lock_pruned: bool,
}

/// How many of a failed command's stderr lines a refusal quotes (the last ones).
const GATE_STDERR_LINES: usize = 40;

/// Variables the caller's cargo gets back from the caller: its toolchain and registry settings,
/// its proxy, and `PATH` (cargo finds rustc and git on it). No token, no `GIT_*`.
const CARGO_PASS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO_NET_OFFLINE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "http_proxy",
    "https_proxy",
    "SSL_CERT_FILE",
];

/// The caller's own cargo: found once on the caller's `PATH` (it is the caller's toolchain, not
/// a pinned tool), then run by its absolute path with the variables of [`CARGO_PASS`] only.
fn cargo_cmd() -> Result<Command> {
    crate::pinned_tools::caller_named(&crate::pinned_tools::caller_named_on_path("cargo")?, CARGO_PASS)
}

fn run(dir: &Path, cmd: &mut Command, what: &str) -> Result<String> {
    let o = cmd
        .current_dir(dir)
        .output()
        .with_context(|| format!("run {what}"))?;
    if !o.status.success() {
        // The LAST lines: a gate that runs a test script prints its FAIL lines and
        // the reason at the end, so the head of its output only says what passed.
        let err = String::from_utf8_lossy(&o.stderr);
        let lines: Vec<&str> = err.trim().lines().collect();
        let n = lines.len();
        let shown = &lines[n.saturating_sub(GATE_STDERR_LINES)..];
        let cut = if n > shown.len() {
            format!("… ({} earlier lines not shown)\n", n - shown.len())
        } else {
            String::new()
        };
        bail!("{what}: {cut}{}", shown.join("\n"));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `tree` extracted into `<d>/src`.
fn extract(repo: &Path, tree: &str, d: &Path) -> Result<std::path::PathBuf> {
    let tar = d.join(".cake-tree.tar");
    git(
        repo,
        &["archive", "--format=tar", "-o", tar.to_str().unwrap(), tree],
        &[],
        None,
    )?;
    let src = d.join("src");
    std::fs::create_dir(&src)?;
    run(&src, crate::pinned_tools::sealed_tar()?.arg("-xf").arg(&tar), "tar -x")?;
    Ok(src)
}

/// How long one gate command may run (seconds) unless `CAKE_GATE_TIMEOUT` says otherwise: a gate is a
/// quick check (a formatter, a linter), never a build.
const GATE_TIMEOUT_SECS: u64 = 120;

/// The gate (`crate::gate`): one check per line, run in order in the slice's tree. The first to
/// fail stops the rest and is the one named, with its last output lines; one past its deadline is
/// killed and named as too slow for a quick check; one that writes to a file of the tree fails,
/// naming the files. A scoped check with nothing of the slice in its scope is skipped and said so.
fn run_gate(src: &Path, g: &str, scoped: Option<&Scoped>, tracked: &[String]) -> Result<()> {
    let secs = std::env::var("CAKE_GATE_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(GATE_TIMEOUT_SECS);
    for c in crate::gate::parse(g)? {
        let what = format!("gate `{}`", c.run);
        let Some(cmd) = crate::gate::command(&c, scoped.map(|s| &s.changes))? else {
            crate::redacted_eprintln!(
                "{}: {what} skipped: none of the slice's changed files is in its scope",
                scoped.map(|s| s.slice.as_str()).unwrap_or("the slice")
            );
            continue;
        };
        let before = crate::gate::fingerprint(src, tracked);
        // the pinned sh, the gate's text is the plan's; the caller's PATH and toolchain homes
        // come back in (PLAN_SH_PASS), nothing else
        let child = crate::pinned_tools::plan_sh()?
            .args(["-c", &cmd])
            .current_dir(src)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .with_context(|| format!("run {what}"))?;
        let pid = child.id();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        let o = match rx.recv_timeout(std::time::Duration::from_secs(secs)) {
            Ok(o) => o.with_context(|| format!("run {what}"))?,
            Err(_) => {
                if let Ok(mut k) = crate::pinned_tools::sealed_kill() {
                    let _ = crate::seal::status_redacted(k.args(["-9", &pid.to_string()]));
                }
                bail!("{what}: timed out after {secs}s (killed): too slow for a quick check");
            }
        };
        let wrote = crate::gate::written(&before, &crate::gate::fingerprint(src, tracked));
        if !wrote.is_empty() {
            bail!(
                "{what}: a check verifies and never writes, and this one changed the slice's {}",
                wrote.join(", ")
            );
        }
        let out = String::from_utf8_lossy(&o.stdout);
        if c.scope == crate::gate::Scope::Lines {
            let ch = &scoped
                .expect("command() refuses a lines check with no changes")
                .changes;
            if let Err(why) = crate::gate::lines_verdict(&c, ch, o.status.success(), &out, src) {
                bail!("{what}: {why}");
            }
            continue;
        }
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            // a formatter's diff goes to stdout, so it counts when stderr is empty
            let text = if err.trim().is_empty() { out } else { err };
            let lines: Vec<&str> = text.trim().lines().collect();
            let n = lines.len();
            let shown = &lines[n.saturating_sub(GATE_STDERR_LINES)..];
            let cut = if n > shown.len() {
                format!("… ({} earlier lines not shown)\n", n - shown.len())
            } else {
                String::new()
            };
            bail!("{what}: {cut}{}", shown.join("\n"));
        }
    }
    Ok(())
}

/// What a scoped check of a slice reads: the slice's name, for what is said, and what it changes
/// from the slice below it (or the base).
#[derive(Debug, Clone)]
pub struct Scoped {
    pub slice: String,
    pub changes: crate::gate::Changes,
}

/// The files of `tree`, as a check's fingerprint reads them.
fn tracked(repo: &Path, tree: &str) -> Result<Vec<String>> {
    Ok(git(
        repo,
        &["ls-tree", "-r", "-z", "--name-only", tree],
        &[],
        None,
    )?
    .split('\0')
    .filter(|s| !s.is_empty())
    .map(str::to_string)
    .collect())
}

/// `toml` with the `members = [ ... ]` entries whose `<dir>/Cargo.toml` is missing under `root`
/// taken out; the dropped entries. Only the one-entry-per-line form is edited; any other form is
/// left as it is (and the load check decides). Comment and blank lines always stay, including a
/// comment above a dropped entry; a dropped entry's own trailing `# comment` goes with it.
pub fn prune_members(toml: &str, root: &Path) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut dropped = vec![];
    let mut inside = false;
    for line in toml.split_inclusive('\n') {
        let t = line.trim();
        if !inside && t.starts_with("members") && t.ends_with('[') {
            inside = true;
        } else if inside && t.starts_with(']') {
            inside = false;
        } else if inside {
            // a comment or blank line is not a member; a trailing `# why` is not part of one
            let entry = t.split('#').next().unwrap_or("");
            let entry = entry.trim().trim_end_matches(',').trim().trim_matches('"');
            if !entry.is_empty()
                && !entry.contains('*')
                && !root.join(entry).join("Cargo.toml").is_file()
            {
                dropped.push(entry.to_string());
                continue;
            }
        }
        out.push_str(line);
    }
    (out, dropped)
}

/// True when `tree` is the tree of the wip commit itself.
fn tree_is_wip_tree(repo: &Path, tree: &str, wip: &str) -> bool {
    let Ok(wip_tree) = git(repo, &["rev-parse", &format!("{wip}^{{tree}}")], &[], None) else {
        return false;
    };
    let Ok(t) = git(repo, &["rev-parse", tree], &[], None) else {
        return false;
    };
    wip_tree.trim() == t.trim()
}

/// Derive the workspace of `tree` (see the module doc). `None` when the tree has no root
/// `[workspace]`. `gate`: a shell command run in the derived tree; its failure refuses the slice.
/// A tree with no root `[workspace]` derives nothing, but the gate still runs in it.
pub fn derive(repo: &Path, tree: &str, wip: &str, gate: Option<&str>) -> Result<Option<Derived>> {
    derive_scoped(repo, tree, wip, gate, None)
}

/// [`derive`], with what the slice changes, for the gate's scoped checks (`crate::gate`).
pub fn derive_scoped(
    repo: &Path,
    tree: &str,
    wip: &str,
    gate: Option<&str>,
    scoped: Option<&Scoped>,
) -> Result<Option<Derived>> {
    let root_toml = match git(repo, &["show", &format!("{tree}:Cargo.toml")], &[], None) {
        Ok(t) if t.lines().any(|l| l.trim() == "[workspace]") => Some(t),
        _ => None,
    };
    if root_toml.is_none() && gate.is_none() {
        return Ok(None);
    }
    let dir = tempfile::tempdir()?;
    let d = dir.path();
    let src = extract(repo, tree, d)?;
    let Some(root_toml) = root_toml else {
        if let Some(g) = gate {
            run_gate(&src, g, scoped, &tracked(repo, tree)?)?;
        }
        return Ok(None);
    };
    let (toml, dropped) = prune_members(&root_toml, &src);
    std::fs::write(src.join("Cargo.toml"), &toml)?;
    let wip_lock = git(repo, &["show", &format!("{wip}:Cargo.lock")], &[], None).ok();
    if let Some(l) = &wip_lock {
        std::fs::write(src.join("Cargo.lock"), l)?;
    }
    if dropped.is_empty() && wip_lock.is_some() && tree_is_wip_tree(repo, tree, wip) {
        // the slice is the whole wip: the wip's own lock stands; the workspace must still load.
        // (A slice that has every workspace member but not every crate manifest or dependency
        // still takes the pruning branch: the wip's lock carries packages only other slices
        // use, and `--locked` would refuse it.)
        run(
            &src,
            cargo_cmd()?.args([
                "metadata",
                "--format-version",
                "1",
                "--offline",
                "--no-deps",
            ]),
            "cargo metadata --offline --no-deps (the slice's workspace does not load)",
        )?;
    } else {
        // cargo prunes the lock to what the members use; no version moves. Offline first; a
        // registry index this machine never cached is read from the network (still no upgrade:
        // the lock pins every version)
        let offline = run(
            &src,
            cargo_cmd()?.args(["metadata", "--format-version", "1", "--offline"]),
            "cargo metadata --offline (the slice's workspace does not load)",
        );
        if let Err(e) = offline {
            if !format!("{e:#}").contains("--offline was specified") {
                return Err(e);
            }
            run(
                &src,
                cargo_cmd()?.args(["metadata", "--format-version", "1"]),
                "cargo metadata (the slice's workspace does not load)",
            )?;
        }
        run(
            &src,
            cargo_cmd()?.args(["metadata", "--format-version", "1", "--locked"]),
            "cargo metadata --locked",
        )?;
    }
    if let Some(g) = gate {
        run_gate(&src, g, scoped, &tracked(repo, tree)?)?;
    }
    // the slice tree with the derived Cargo.toml and Cargo.lock
    let index = d.join(".cake-index");
    let idx = index.to_str().unwrap();
    let env = [("GIT_INDEX_FILE", idx)];
    git(repo, &["read-tree", tree], &env, None)?;
    let mut lock_pruned = false;
    for f in ["Cargo.toml", "Cargo.lock"] {
        let p = src.join(f);
        if !p.is_file() {
            continue;
        }
        let blob = git(repo, &["hash-object", "-w", p.to_str().unwrap()], &[], None)?;
        if f == "Cargo.lock" {
            lock_pruned = wip_lock.as_deref() != Some(&std::fs::read_to_string(&p)?);
        }
        git(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{},{f}", blob.trim()),
            ],
            &env,
            None,
        )?;
    }
    let tree = git(repo, &["write-tree"], &env, None)?.trim().to_string();
    Ok(Some(Derived {
        tree,
        dropped,
        lock_pruned,
    }))
}
