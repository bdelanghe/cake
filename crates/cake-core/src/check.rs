//! A slice's own check ([`crate::cut::Meta::check`] / [`crate::cut::Slice::check`]): a shell
//! command run in the slice's own extracted tree, cached by the tree (and its parent, since a
//! check like a secret scan over the commit's diff depends on both). `cake fix` runs one per
//! slice, in stack order, and looks for the hunk move that makes a failing one pass.
//!
//! `{crates}` in the command becomes `-p <name>` for every crate the slice's own derived
//! workspace has (read back from its already-pruned `Cargo.toml`; see [`crate::cargo::derive`]),
//! so `CI=true cargo test {crates}` only tests what the slice's tree actually builds.
//!
//! A tool a check needs that only a later slice's own hunk provides (an installed binary, a
//! vendored script) is named in `[meta] check_provides`. The caller resolves each entry to an
//! owner and, for a slice whose chain does not hold that owner, passes the tool's name in
//! `hidden`: the command then runs with a `PATH` built fresh from the real one, that name left
//! out, so a check that fails closed without the tool fails here the same way it would under the
//! CI that only the later slice's workflow sets up.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::bake::Baked;
use crate::tree::{self, git};

/// How many of a check's combined stdout+stderr lines a report quotes (the last ones: a test
/// runner's own failure lines, not its setup chatter).
const CHECK_LOG_LINES: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub slice: String,
    pub tree: String,
    pub ok: bool,
    /// true when this came from the cache (the tree, parent, command and hidden tools all
    /// matched a previous run): the check did not run again.
    pub cached: bool,
    /// the last lines of the command's output; empty on a cached pass.
    pub log: String,
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The cache key: the slice's tree, its parent's (a check can read the diff between them), the
/// RAW command (before `{crates}` substitution — the tree already decides what that expands to,
/// so this is checked before extracting anything), and which tools were hidden from `PATH`.
fn cache_key(tree: &str, parent_tree: &str, cmd: &str, hidden: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(tree.as_bytes());
    h.update([0u8]);
    h.update(parent_tree.as_bytes());
    h.update([0u8]);
    h.update(cmd.as_bytes());
    h.update([0u8]);
    for t in hidden {
        h.update(t.as_bytes());
        h.update(b",");
    }
    hex(h.finalize())
}

fn cache_path(dir: &Path, key: &str) -> std::path::PathBuf {
    dir.join(format!("{key}.check"))
}

fn load_cache(dir: &Path, key: &str) -> Option<(bool, String)> {
    let text = std::fs::read_to_string(cache_path(dir, key)).ok()?;
    let (status, log) = text.split_once('\n').unwrap_or((text.as_str(), ""));
    Some((status == "ok", log.to_string()))
}

fn save_cache(dir: &Path, key: &str, ok: bool, log: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        cache_path(dir, key),
        format!("{}\n{log}", if ok { "ok" } else { "fail" }),
    )?;
    Ok(())
}

/// `{crates}` -> `-p <name>` for every crate, space-joined; `{crates}` -> "" when there are none.
fn substitute(cmd: &str, crates: &[String]) -> String {
    if !cmd.contains("{crates}") {
        return cmd.to_string();
    }
    let flags = crates
        .iter()
        .map(|c| format!("-p {c}"))
        .collect::<Vec<_>>()
        .join(" ");
    cmd.replace("{crates}", &flags)
}

/// The crates a slice's own extracted tree has: its root `Cargo.toml`'s `workspace.members`
/// (already pruned to what the slice's tree holds, by [`crate::cargo::derive`]), each resolved to
/// its `[package] name`. Empty when the tree has no workspace.
pub fn touched_crates(dir: &Path) -> Vec<String> {
    let Ok(root) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
        return vec![];
    };
    let Ok(t) = toml::from_str::<toml::Value>(&root) else {
        return vec![];
    };
    let members = t
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    let mut names = vec![];
    for m in members {
        let Some(rel) = m.as_str() else { continue };
        if rel.contains('*') {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join(rel).join("Cargo.toml")) else {
            continue;
        };
        let name = toml::from_str::<toml::Value>(&text)
            .ok()
            .and_then(|v| v.get("package")?.get("name")?.as_str().map(str::to_string))
            .unwrap_or_else(|| rel.rsplit('/').next().unwrap_or(rel).to_string());
        names.push(name);
    }
    names.sort();
    names.dedup();
    names
}

/// A fresh `PATH` built from the real one with every name in `hide` left out (first match per
/// name wins, same as a real `PATH` lookup), as a symlink farm. The returned `TempDir` must
/// outlive the command that uses the path.
fn masked_path(hide: &[String], base_path: &str) -> Result<(String, tempfile::TempDir)> {
    let farm = tempfile::tempdir()?;
    let mut seen = BTreeSet::new();
    for dir in std::env::split_paths(base_path) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let name_s = name.to_string_lossy().into_owned();
            if hide.contains(&name_s) || !seen.insert(name_s) {
                continue;
            }
            #[cfg(unix)]
            {
                let _ = std::os::unix::fs::symlink(e.path(), farm.path().join(&name));
            }
        }
    }
    Ok((farm.path().to_string_lossy().into_owned(), farm))
}

fn exec(dir: &Path, cmd: &mut Command) -> Result<(bool, String)> {
    let o = cmd.current_dir(dir).output().context("run the check")?;
    let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&o.stderr));
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    let shown = &lines[n.saturating_sub(CHECK_LOG_LINES)..];
    let log = if n > shown.len() {
        format!(
            "… ({} earlier lines not shown)\n{}",
            n - shown.len(),
            shown.join("\n")
        )
    } else {
        shown.join("\n")
    };
    Ok((o.status.success(), log))
}

/// `tree` extracted whole into `dir` (a plain `tar -x`, no `src/` subdirectory: the check runs
/// as if it were the slice's own checkout).
fn extract(repo: &Path, tree: &str, dir: &Path) -> Result<()> {
    let tar = dir.join(".cake-check.tar");
    git(
        repo,
        &["archive", "--format=tar", "-o", tar.to_str().unwrap(), tree],
        &[],
        None,
    )?;
    let (ok, log) = exec(dir, Command::new("tar").arg("-xf").arg(&tar))?;
    std::fs::remove_file(&tar).ok();
    if !ok {
        anyhow::bail!("tar -x {tree}: {log}");
    }
    Ok(())
}

/// Run `cmd` (after `{crates}` substitution) in `baked`'s own tree, read-only against `repo` (a
/// `git archive`, never a worktree or an index): check the cache BEFORE extracting anything (the
/// tree already determines what `{crates}` would expand to, so the raw command is as unique a
/// key as the expanded one, and a cache hit then costs nothing — no archive, no tar, no process);
/// only a miss extracts and runs. Cached by the tree, the parent's tree, the raw command and
/// `hidden`. `cache_dir`: `None` never reads or writes a cache. `baked.parent` (a commit, not a
/// tree) is exported as `CAKE_PARENT`, alongside `CAKE_REPO`, `CAKE_COMMIT` and `CAKE_SLICE`, so a
/// check that needs the real repo's history (a secret scan over the commit's own diff, the way
/// the pre-push hook runs it) can read it: the extracted tree has none of its own.
pub fn run(
    repo: &Path,
    baked: &Baked,
    cmd: &str,
    hidden: &[String],
    cache_dir: Option<&Path>,
) -> Result<Outcome> {
    let parent_tree = tree::tree_of(repo, &baked.parent).unwrap_or_default();
    let key = cache_key(&baked.tree, &parent_tree, cmd, hidden);
    if let Some(dir) = cache_dir
        && let Some((ok, log)) = load_cache(dir, &key)
    {
        return Ok(Outcome {
            slice: baked.slice.clone(),
            tree: baked.tree.clone(),
            ok,
            cached: true,
            log,
        });
    }
    let work = tempfile::tempdir()?;
    extract(repo, &baked.tree, work.path())?;
    let crates = touched_crates(work.path());
    let full_cmd = substitute(cmd, &crates);
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(&full_cmd);
    // a check that needs the real repo's history (a secret scan over the commit's own diff, the
    // way the pre-push hook runs it: `gitleaks git "$CAKE_REPO" --log-opts="$CAKE_PARENT..$CAKE_COMMIT"`)
    // reads these; the extracted tree in `work` has no history of its own to scan.
    sh.env("CAKE_REPO", repo)
        .env("CAKE_COMMIT", &baked.commit)
        .env("CAKE_PARENT", &baked.parent)
        .env("CAKE_SLICE", &baked.slice);
    let real_path = std::env::var("PATH").unwrap_or_default();
    let _farm = if !hidden.is_empty() {
        let (path, farm) = masked_path(hidden, &real_path)?;
        sh.env("PATH", path);
        Some(farm)
    } else {
        None
    };
    let (ok, log) = exec(work.path(), &mut sh)?;
    if let Some(dir) = cache_dir {
        save_cache(dir, &key, ok, &log)?;
    }
    Ok(Outcome {
        slice: baked.slice.clone(),
        tree: baked.tree.clone(),
        ok,
        cached: false,
        log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crates_placeholder_becomes_dash_p_per_crate() {
        assert_eq!(
            substitute("cargo test {crates} --locked", &["a".into(), "b".into()]),
            "cargo test -p a -p b --locked"
        );
        assert_eq!(substitute("cargo test {crates}", &[]), "cargo test ");
        assert_eq!(substitute("echo hi", &["a".into()]), "echo hi");
    }

    #[test]
    fn cache_round_trips_and_keys_on_parent_and_hidden_too() {
        let dir = tempfile::tempdir().unwrap();
        let k1 = cache_key("t", "p1", "cmd", &[]);
        let k2 = cache_key("t", "p2", "cmd", &[]);
        let k3 = cache_key("t", "p1", "cmd", &["x".into()]);
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert!(load_cache(dir.path(), &k1).is_none());
        save_cache(dir.path(), &k1, true, "all good").unwrap();
        assert_eq!(
            load_cache(dir.path(), &k1),
            Some((true, "all good".to_string()))
        );
        save_cache(dir.path(), &k1, false, "boom").unwrap();
        assert_eq!(
            load_cache(dir.path(), &k1),
            Some((false, "boom".to_string()))
        );
    }

    #[test]
    fn masked_path_hides_only_the_named_tool() {
        // a pure function: a synthetic PATH in, a symlink farm out — no process environment
        // touched, so this is safe next to every other test `cargo test` runs concurrently.
        let bin = tempfile::tempdir().unwrap();
        for name in ["keep-me", "hide-me"] {
            let p = bin.path().join(name);
            std::fs::write(&p, "#!/bin/sh\necho hi\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let (path, _farm) =
            masked_path(&["hide-me".to_string()], &bin.path().display().to_string()).unwrap();
        assert!(!path.is_empty());
        let farm_dir = std::path::Path::new(&path);
        assert!(farm_dir.join("keep-me").exists());
        assert!(!farm_dir.join("hide-me").exists());
    }
}
