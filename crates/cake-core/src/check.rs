//! A slice's own check ([`crate::cut::Meta::check`] / [`crate::cut::Slice::check`]): a shell
//! command run in the slice's own extracted tree, cached by the tree (and its parent, since a
//! check like a secret scan over the commit's diff depends on both). `cake fix` runs one per
//! slice, in stack order, and looks for the hunk move that makes a failing one pass.
//!
//! `{crates}` in the command becomes `-p <name>` for every crate the slice's own derived
//! workspace has (read back from its already-pruned `Cargo.toml`; see [`crate::cargo::derive`]),
//! so `CI=true cargo test {crates}` only tests what the slice's tree actually builds. Unless the
//! caller's own environment already sets `CARGO_TARGET_DIR`, every check shares one build cache
//! under the repo's own `.git` (`<git-common-dir>/cake/target`), so a cargo-based check across
//! many slices and rounds is not a cold build every time.
//!
//! A tool a check needs that only a later slice's own hunk provides (an installed binary, a
//! vendored script) is named in `[meta] check_provides`. The caller resolves each entry to an
//! owner and, for a slice whose chain does not hold that owner, passes the tool's name in
//! `hidden`: the command then runs with a `PATH` built fresh from the real one, that name left
//! out, so a check that fails closed without the tool fails here the same way it would under the
//! CI that only the later slice's workflow sets up.
//!
//! A check is given `timeout` to finish; past it, the whole process group it started (so a
//! `cargo test` that forked a hung test binary does not survive as an orphan) is killed and the
//! run counts as a failure. Only a PASS is cached: a FAIL always runs again, since a transient or
//! environment-dependent failure (a tool not installed on this machine, a flaky test) should
//! never stick around poisoning a later, better-informed run the way a cached PASS safely can
//! (the tree, and so the content, is unchanged either way).

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::bake::Baked;
use crate::tree::{self, git};

/// How many of a check's combined stdout+stderr lines a report quotes (the last ones: a test
/// runner's own failure lines, not its setup chatter).
const CHECK_LOG_LINES: usize = 40;

/// The sane default for `run`'s `timeout`: generous enough for a cold `cargo test` of a mid-size
/// crate (observed: just under 3 minutes for toolpath-goldens and its dependency tree, without a
/// shared target dir), short enough that a hung check does not stall a round forever.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub slice: String,
    pub tree: String,
    pub ok: bool,
    /// true when this came from the cache: only a PASS is ever cached (see the module doc), so
    /// this is never true alongside `ok: false`.
    pub cached: bool,
    /// true when `ok: false` because `timeout` ran out, not because the command itself failed.
    pub timed_out: bool,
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

fn cache_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.check"))
}

/// A cached PASS, or `None` (a miss, or — since a FAIL is never written — any run that failed).
fn load_cache(dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(cache_path(dir, key)).ok()?;
    let (status, log) = text.split_once('\n').unwrap_or((text.as_str(), ""));
    (status == "ok").then(|| log.to_string())
}

/// Only a PASS is written; see the module doc for why a FAIL is never cached.
fn save_pass(dir: &Path, key: &str, log: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(cache_path(dir, key), format!("ok\n{log}"))?;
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

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    let shown = &lines[n.saturating_sub(CHECK_LOG_LINES)..];
    if n > shown.len() {
        format!(
            "… ({} earlier lines not shown)\n{}",
            n - shown.len(),
            shown.join("\n")
        )
    } else {
        shown.join("\n")
    }
}

/// Run `cmd` to completion or `timeout`, in its own process group so a timeout, or any kill, takes
/// every process it started with it (a `cargo test` that forked a hung test binary, say) — not
/// just the shell cake spawned. stdout and stderr are read concurrently on their own threads so a
/// chatty command cannot deadlock the wait by filling a pipe nobody is draining.
fn exec(dir: &Path, cmd: &mut Command, timeout: Duration) -> Result<(bool, String, bool)> {
    cmd.current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // its own group, pgid == its own pid
    }
    let mut child = cmd.spawn().context("spawn the check")?;
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let out_buf = Arc::new(Mutex::new(Vec::new()));
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let (ob, eb) = (out_buf.clone(), err_buf.clone());
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        *ob.lock().unwrap() = b;
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b);
        *eb.lock().unwrap() = b;
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait().context("wait for the check")? {
            Some(s) => break s,
            None => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    kill_group(pid);
                    break child.wait().context("reap the killed check")?;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    let _ = t_out.join();
    let _ = t_err.join();

    let mut text = String::from_utf8_lossy(&out_buf.lock().unwrap()).into_owned();
    text.push_str(&String::from_utf8_lossy(&err_buf.lock().unwrap()));
    let mut log = tail(&text);
    if timed_out {
        log = format!("{log}\n[cake: killed after it ran past the {}s timeout]", timeout.as_secs());
    }
    Ok((!timed_out && status.success(), log, timed_out))
}

/// Kill the whole process group `pid` leads (`pid` is both the leading process's id and, since
/// [`exec`] put it in a fresh group of its own, the group id): `kill -KILL -<pid>`, a plain `kill`
/// call rather than a new dependency, since std has no "signal a process group" of its own. The
/// `--` keeps the negative id from being read as an option. Also used by the signed pass's box
/// fetch.
#[cfg(unix)]
pub fn kill_group(pid: u32) {
    if let Ok(mut k) = crate::pinned_tools::sealed_kill() {
        let _ = k
            .args(["-KILL", "--", &format!("-{pid}")])
            .stderr(std::process::Stdio::null())
            .status();
    }
}
#[cfg(not(unix))]
pub fn kill_group(_pid: u32) {}

/// `tree` extracted whole into `dir` (a plain `tar -x`, no `src/` subdirectory: the check runs
/// as if it were the slice's own checkout).
pub(crate) fn extract(repo: &Path, tree: &str, dir: &Path) -> Result<()> {
    let tar = dir.join(".cake-check.tar");
    git(
        repo,
        &["archive", "--format=tar", "-o", tar.to_str().unwrap(), tree],
        &[],
        None,
    )?;
    let mut untar = crate::pinned_tools::sealed_tar()?;
    let (ok, log, _timed_out) = exec(dir, untar.arg("-xf").arg(&tar), DEFAULT_TIMEOUT)?;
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
/// `hidden` — PASS only, see the module doc. `cache_dir`: `None` never reads or writes a cache.
/// `baked.parent` (a commit, not a tree) is exported as `CAKE_PARENT`, alongside `CAKE_REPO`,
/// `CAKE_COMMIT` and `CAKE_SLICE`, so a check that needs the real repo's history (a secret scan
/// over the commit's own diff, the way the pre-push hook runs it) can read it: the extracted tree
/// has none of its own. `timeout`: past it the check's whole process group is killed and it counts
/// as a failure (never cached, like any other failure).
#[allow(clippy::too_many_arguments)]
pub fn run(
    repo: &Path,
    baked: &Baked,
    cmd: &str,
    hidden: &[String],
    cache_dir: Option<&Path>,
    timeout: Duration,
) -> Result<Outcome> {
    let parent_tree = tree::tree_of(repo, &baked.parent).unwrap_or_default();
    let key = cache_key(&baked.tree, &parent_tree, cmd, hidden);
    if let Some(dir) = cache_dir
        && let Some(log) = load_cache(dir, &key)
    {
        return Ok(Outcome {
            slice: baked.slice.clone(),
            tree: baked.tree.clone(),
            ok: true,
            cached: true,
            timed_out: false,
            log,
        });
    }
    let work = tempfile::tempdir()?;
    extract(repo, &baked.tree, work.path())?;
    let crates = touched_crates(work.path());
    let full_cmd = substitute(cmd, &crates);
    // the pinned sh; the check's text keeps the caller's tools by bare name, so the plan-shell
    // variables (see `pinned_tools::PLAN_SH_PASS`) come back in, and the CAKE_* ones below on top
    let mut sh = crate::pinned_tools::plan_sh()?;
    sh.arg("-c").arg(&full_cmd);
    // a check that needs the real repo's history (a secret scan over the commit's own diff, the
    // way the pre-push hook runs it: `gitleaks git "$CAKE_REPO" --log-opts="$CAKE_PARENT..$CAKE_COMMIT"`)
    // reads these; the extracted tree in `work` has no history of its own to scan.
    sh.env("CAKE_REPO", repo)
        .env("CAKE_COMMIT", &baked.commit)
        .env("CAKE_PARENT", &baked.parent)
        .env("CAKE_SLICE", &baked.slice);
    // one build cache across every slice and round, unless the caller already set one: without
    // this a cargo-based check's target dir defaults to <extracted tmpdir>/target, a cold build
    // every single time (a fresh tmpdir every call), measured at ~3 minutes for a mid-size crate.
    if std::env::var_os("CARGO_TARGET_DIR").is_none()
        && let Ok(common) = tree::git_common_dir(repo)
    {
        sh.env("CARGO_TARGET_DIR", common.join("cake").join("target"));
    }
    let real_path = std::env::var("PATH").unwrap_or_default();
    let _farm = if !hidden.is_empty() {
        let (path, farm) = masked_path(hidden, &real_path)?;
        sh.env("PATH", path);
        Some(farm)
    } else {
        None
    };
    let (ok, log, timed_out) = exec(work.path(), &mut sh, timeout)?;
    if ok && let Some(dir) = cache_dir {
        save_pass(dir, &key, &log)?;
    }
    Ok(Outcome {
        slice: baked.slice.clone(),
        tree: baked.tree.clone(),
        ok,
        cached: false,
        timed_out,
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
    fn only_a_pass_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let k1 = cache_key("t", "p1", "cmd", &[]);
        let k2 = cache_key("t", "p2", "cmd", &[]);
        let k3 = cache_key("t", "p1", "cmd", &["x".into()]);
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert!(load_cache(dir.path(), &k1).is_none());
        save_pass(dir.path(), &k1, "all good").unwrap();
        assert_eq!(load_cache(dir.path(), &k1), Some("all good".to_string()));
        // nothing writes a FAIL; a stray "fail" line on disk (an old format, or hand-edited) is
        // never trusted as a pass either.
        std::fs::write(cache_path(dir.path(), &k2), "fail\nboom").unwrap();
        assert!(load_cache(dir.path(), &k2).is_none());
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

    #[test]
    fn a_hung_command_is_killed_at_the_timeout_group_and_all() {
        // the child forks a grandchild that sleeps far longer than the timeout; if only the
        // direct child were killed, the grandchild would survive as an orphan and this test's own
        // process would still be waiting on it when the harness tears the test down.
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("sleep 30 & wait");
        let started = Instant::now();
        let (ok, log, timed_out) = exec(dir.path(), &mut cmd, Duration::from_millis(300)).unwrap();
        assert!(!ok);
        assert!(timed_out);
        assert!(log.contains("timeout"));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the kill should land well before the sleep would have finished on its own"
        );
    }

    #[test]
    fn a_command_that_finishes_well_inside_the_timeout_passes_with_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("echo hello; exit 0");
        let (ok, log, timed_out) = exec(dir.path(), &mut cmd, Duration::from_secs(5)).unwrap();
        assert!(ok);
        assert!(!timed_out);
        assert!(log.contains("hello"));
    }
}
