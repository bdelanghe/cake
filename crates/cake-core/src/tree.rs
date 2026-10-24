//! Git side: the diff, and the tree property (slices then the fridge rebuild wip's tree exactly).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::cut::Cut;
use crate::diff::{Unit, parse};
use crate::resolve::resolve;

fn git(repo: &Path, args: &[&str], envs: &[(&str, &str)], stdin: Option<&str>) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(repo)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    if stdin.is_some() {
        c.stdin(Stdio::piped());
    }
    let mut child = c.spawn().context("run git")?;
    if let (Some(s), Some(mut i)) = (stdin, child.stdin.take()) {
        i.write_all(s.as_bytes())?;
    }
    let o = child.wait_with_output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The commit id a ref resolves to.
pub fn rev(repo: &Path, r: &str) -> Result<String> {
    Ok(
        git(repo, &["rev-parse", &format!("{r}^{{commit}}")], &[], None)?
            .trim()
            .to_string(),
    )
}

/// The units of `base..wip`.
pub fn units(repo: &Path, base: &str, wip: &str) -> Result<Vec<Unit>> {
    let d = git(
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--binary",
            base,
            wip,
        ],
        &[],
        None,
    )?;
    Ok(parse(&d))
}

fn patch_of(units: &[&Unit]) -> String {
    let mut out = String::new();
    let mut last = "";
    for u in units {
        if u.header != last {
            out.push_str(&u.header);
            last = &u.header;
        }
        if !u.body.is_empty() {
            out.push_str(&u.body);
            out.push('\n');
        }
    }
    out
}

/// `cake slice`: apply each slice then the fridge in order onto `base`; for each write
/// `<out>/<id with / as _>/patch` (that step's diff) and return (owner, tree id after it).
pub fn slice(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    out: &Path,
) -> Result<Vec<(String, String)>> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    slice_with(repo, base, cut, out, &us, &owned)
}

/// The units of `base..wip` and who owns each; every other function here has a `_with` form that
/// takes this, so a verb resolves once.
pub fn resolved(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<(Vec<Unit>, Owned)> {
    let us = units(repo, base, wip)?;
    let owned = resolve(&us, cut).map_err(|p| {
        anyhow::anyhow!(
            p.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        )
    })?;
    Ok((us, owned))
}

pub type Owned = std::collections::BTreeMap<String, Vec<usize>>;

pub fn slice_with(
    repo: &Path,
    base: &str,
    cut: &Cut,
    out: &Path,
    us: &[Unit],
    owned: &Owned,
) -> Result<Vec<(String, String)>> {
    let idx = tempfile::NamedTempFile::new()?;
    let idx_path = idx.path().to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    std::fs::remove_file(idx.path()).ok();
    git(repo, &["read-tree", base], &env, None)?;
    let mut prev = git(repo, &["write-tree"], &env, None)?.trim().to_string();
    let mut made = Vec::new();
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    for o in order {
        if let Some(ix) = owned.get(&o) {
            let refs: Vec<&Unit> = ix.iter().map(|&i| &us[i]).collect();
            git(
                repo,
                &["apply", "--cached", "--unidiff-zero", "--binary", "-"],
                &env,
                Some(&patch_of(&refs)),
            )
            .with_context(|| format!("apply {o}"))?;
        }
        let tree = git(repo, &["write-tree"], &env, None)?.trim().to_string();
        let patch = git(
            repo,
            &["diff-tree", "-p", "--binary", &prev, &tree],
            &[],
            None,
        )?;
        let dir = out.join(o.replace('/', "_"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("patch"), patch)?;
        std::fs::write(dir.join("tree"), &tree)?;
        prev = tree.clone();
        made.push((o, tree));
    }
    Ok(made)
}

/// Apply each slice in order, then the fridge, on a scratch index starting at `base`; the result must be
/// wip's tree. Returns the tree id after each owner, in order.
pub fn tree_check(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<()> {
    let (us, owned) = resolved(repo, base, wip, cut)?;
    tree_check_with(repo, base, wip, cut, &us, &owned)
}

pub fn tree_check_with(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
) -> Result<()> {
    let idx = tempfile::NamedTempFile::new()?;
    let idx_path = idx.path().to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    std::fs::remove_file(idx.path()).ok();
    git(repo, &["read-tree", base], &env, None)?;
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    for o in &order {
        let Some(ix) = owned.get(o) else { continue };
        let refs: Vec<&Unit> = ix.iter().map(|&i| &us[i]).collect();
        git(
            repo,
            &["apply", "--cached", "--unidiff-zero", "--binary", "-"],
            &env,
            Some(&patch_of(&refs)),
        )
        .with_context(|| format!("apply {o}"))?;
    }
    let got = git(repo, &["write-tree"], &env, None)?;
    let want = git(repo, &["rev-parse", &format!("{wip}^{{tree}}")], &[], None)?;
    if got.trim() != want.trim() {
        bail!(
            "slices + fridge build tree {} but wip's tree is {}",
            got.trim(),
            want.trim()
        );
    }
    Ok(())
}

/// The tree `base` becomes when every owner EXCEPT `skip` is applied: wip without that owner's
/// hunks. Writes nothing but a scratch index; returns the tree id.
pub fn tree_without(
    repo: &Path,
    base: &str,
    cut: &Cut,
    us: &[Unit],
    owned: &Owned,
    skip: &str,
) -> Result<String> {
    let idx = tempfile::NamedTempFile::new()?;
    let idx_path = idx.path().to_str().unwrap().to_string();
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    std::fs::remove_file(idx.path()).ok();
    git(repo, &["read-tree", base], &env, None)?;
    let order: Vec<String> = cut
        .slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .collect();
    for o in order.iter().filter(|o| *o != skip) {
        let Some(ix) = owned.get(o) else { continue };
        let refs: Vec<&Unit> = ix.iter().map(|&i| &us[i]).collect();
        git(
            repo,
            &["apply", "--cached", "--unidiff-zero", "--binary", "-"],
            &env,
            Some(&patch_of(&refs)),
        )
        .with_context(|| format!("apply {o}"))?;
    }
    Ok(git(repo, &["write-tree"], &env, None)?.trim().to_string())
}
