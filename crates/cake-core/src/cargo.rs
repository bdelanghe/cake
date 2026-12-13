//! A slice's Cargo workspace, derived for the slice. A cut gives the root `Cargo.toml` and
//! `Cargo.lock` whole to one slice, so every other slice's workspace names crates it does not have
//! and cargo cannot load it. For each slice tree with a root `[workspace]`:
//! - `members` keeps the entries whose crate is in the tree (a glob entry is kept as written);
//! - `Cargo.lock` is the wip's, pruned by cargo (`cargo metadata --offline`) to what those members
//!   use, so no version moves and the result is a function of the tree and the wip;
//! - the workspace must then load (`cargo metadata --offline --locked`), or the slice is refused;
//! - optionally the plan's gate (`[meta] gate`, a shell command) runs in the slice's tree, with or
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
    run(&src, Command::new("tar").arg("-xf").arg(&tar), "tar -x")?;
    Ok(src)
}

/// Whether an offline `cargo metadata` failed only because this machine's cache lacks something
/// the lock names: an index never fetched ("--offline was specified"), or a crate the cached index
/// does not list yet, which cargo reports as a failed version selection with its offline-mode
/// reminder. Either is read from the network next, the lock still pinning every version.
fn offline_miss(e: &str) -> bool {
    e.contains("--offline was specified")
        || e.contains("you're using offline mode")
        || (e.contains("failed to select a version") || e.contains("no matching package named"))
}

fn run_gate(src: &Path, g: &str) -> Result<()> {
    run(
        src,
        Command::new("sh").args(["-c", g]),
        &format!("gate `{g}`"),
    )
    .map(|_| ())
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
            run_gate(&src, g)?;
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
            Command::new("cargo").args([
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
            Command::new("cargo").args(["metadata", "--format-version", "1", "--offline"]),
            "cargo metadata --offline (the slice's workspace does not load)",
        );
        if let Err(e) = offline {
            if !offline_miss(&format!("{e:#}")) {
                return Err(e);
            }
            run(
                &src,
                Command::new("cargo").args(["metadata", "--format-version", "1"]),
                "cargo metadata (the slice's workspace does not load)",
            )?;
        }
        run(
            &src,
            Command::new("cargo").args(["metadata", "--format-version", "1", "--locked"]),
            "cargo metadata --locked",
        )?;
    }
    if let Some(g) = gate {
        run_gate(&src, g)?;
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

#[cfg(test)]
mod offline_tests {
    use super::offline_miss;

    #[test]
    fn a_crate_the_cached_index_lacks_is_read_online_and_a_broken_workspace_is_not() {
        // empathic/planar's order, 2026-12-13: russh's universal-hash needs a crate this cache never saw
        assert!(offline_miss(
            "cargo metadata --offline (the slice's workspace does not load): error: failed to select a version for `ctutils`.\n    ... required by package `universal-hash v0.6.1`\n    ... which satisfies dependency `universal-hash = \"^0.6\"` of package `russh v0.65.2`\nAs a reminder, you're using offline mode (--offline) which can sometimes cause surprising resolution failures"
        ));
        assert!(offline_miss("error: no matching package named `ctutils` found"));
        assert!(offline_miss("attempting to make an HTTP request, but --offline was specified"));
        assert!(!offline_miss("error: failed to parse manifest at `/x/Cargo.toml`"));
    }
}
