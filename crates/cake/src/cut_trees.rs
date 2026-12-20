//! `cake cut`: the cut over two source trees, for a sandboxed build with no repository and no network.
//!
//!   cake cut --base-tree DIR --wip-tree DIR --out DIR [--only QUALITY [--root]]
//!            [--base-rev SHA --wip-rev SHA --when SECS]
//!
//! The trees are what a flake's `flake = false` inputs give: files, no history. cake commits the base
//! tree, then the wip tree on it, in a fresh repository under `$TMPDIR` with a fixed identity at a
//! fixed time, so the scratch commits are a function of the two trees alone. The cut is keyed by
//! content: give it only the trees and an amend that changes a commit's message, author or date
//! (same tree) gives the same derivation and the same out. The revs and `--when` are for a caller
//! that wants them named (the plan and report then say the real revs; `inputs.json` holds them);
//! the generated flake passes them only to `apps.cut`.
//!
//! A stacked slice is cut with `--base-tree` its parent's tree: base for the first, the slice below
//! for the next (`--root` writes the slice's whole tree to `root/`, to be the next one's base). The plan is derived
//! from the wip's own intent records and names registry ([`crate::derived_plan_only`]), which refuses a
//! selector that reaches nothing and any two selectors that overlap (`names::check`).
//!
//! `$out` (no `--only`): `plan.toml`, `report.json`, `slices/<id>/patch` and `slices/<id>/tree` in plan
//! order, `slices.tsv`, `fridge` (one take per line) and `inputs.json` (the real revs).
//! With `--only QUALITY`: only that quality's intent records and the names they cite are read, so the
//! slice is what its own selectors reach and the rest is fridge: `patch`, `tree`, `plan.toml`,
//! `report.json`, `fridge`, `base-tree` (the tree id it stands on), `changes` and `files/`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;

fn git(repo: &Path, when: &str, args: &[&str]) -> Result<String> {
    let o = cake_core::pinned_tools::account_git()?
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "cake")
        .env("GIT_AUTHOR_EMAIL", "cut@cake.invalid")
        .env("GIT_COMMITTER_NAME", "cake")
        .env("GIT_COMMITTER_EMAIL", "cut@cake.invalid")
        .env("GIT_AUTHOR_DATE", format!("@{when} +0000"))
        .env("GIT_COMMITTER_DATE", format!("@{when} +0000"))
        .output()
        .context("git")?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn need(args: &[String], flag: &str) -> Result<String> {
    let v = crate::cli::arg(args, flag, "");
    if v.is_empty() {
        bail!("cake cut: {flag} is required");
    }
    Ok(v)
}

/// Write what turns tree `from` into tree `to` (both in `r`) as whole files under `out`: `changes`
/// lists `M <exec 0|1> <path>` (content in `files/<path>`) or `D - <path>`. Returns the paths.
fn write_changes(r: &Path, when: &str, from: &str, to: &str, out: &Path) -> Result<Vec<String>> {
    let listed = git(r, when, &["diff-tree", "-r", "--no-renames", from, to])?;
    let mut changes = String::new();
    let mut paths = Vec::new();
    for l in listed.lines().filter(|l| !l.is_empty()) {
        let (meta, path) = l.split_once('\t').context("diff-tree line")?;
        let f: Vec<&str> = meta.split_whitespace().collect();
        let (mode, status) = (f[1], f[4]);
        paths.push(path.to_string());
        if status == "D" {
            changes += &format!("D\t-\t{path}\n");
            continue;
        }
        if mode != "100644" && mode != "100755" {
            bail!("{path} has mode {mode}; only plain files are written");
        }
        let blob = cake_core::pinned_tools::account_git()?
            .arg("-C")
            .arg(r)
            .args(["cat-file", "blob", &format!("{to}:{path}")])
            .output()?;
        if !blob.status.success() {
            bail!("git cat-file {to}:{path} failed");
        }
        let dest = out.join("files").join(path);
        std::fs::create_dir_all(dest.parent().context("file path")?)?;
        std::fs::write(&dest, &blob.stdout)?;
        changes += &format!("M\t{}\t{path}\n", u8::from(mode == "100755"));
    }
    std::fs::write(out.join("changes"), changes)?;
    Ok(paths)
}

/// The files a `changes` list (from [`write_changes`]) names, read back from `dir`.
fn read_changes(dir: &Path) -> Result<Vec<(String, Option<(Vec<u8>, bool)>)>> {
    let mut files = Vec::new();
    for l in std::fs::read_to_string(dir.join("changes"))?.lines() {
        let mut f = l.splitn(3, '\t');
        let (k, x, path) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
        match k {
            "D" => files.push((path.to_string(), None)),
            "M" => files.push((path.to_string(), Some((std::fs::read(dir.join("files").join(path))?, x == "1")))),
            _ => bail!("bad changes line {l:?} in {}", dir.display()),
        }
    }
    Ok(files)
}

/// A directory flag as an absolute path (git runs with -C elsewhere).
fn abs_dir(args: &[String], f: &str) -> Result<String> {
    let p = std::fs::canonicalize(need(args, f)?).with_context(|| format!("{f}"))?;
    Ok(p.to_str().context("tree path")?.to_string())
}

/// A fresh scratch repository under `$TMPDIR` holding the base tree on `main` and the wip tree on
/// `wip` (checked out), committed with a fixed identity at `when`. Returns (scratch dir, repo).
fn scratch_repo(tag: &str, base_tree: &str, wip_tree: &str, base_rev: &str, wip_rev: &str, when: &str) -> Result<(PathBuf, PathBuf)> {
    let scratch = std::env::temp_dir().join(format!("cake-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)?;
    let r = scratch.join("repo");
    let rs = r.to_str().context("scratch path")?;
    git(&scratch, when, &["init", "-q", "-b", "main", rs])?;
    // each tree added straight from where it is (-f: a .gitignore in the tree drops nothing)
    git(&r, when, &["--work-tree", base_tree, "add", "-A", "-f"])?;
    git(&r, when, &["commit", "-q", "--allow-empty", "-m", &format!("base {base_rev}")])?;
    git(&r, when, &["branch", "wip"])?;
    git(&r, when, &["symbolic-ref", "HEAD", "refs/heads/wip"])?;
    git(&r, when, &["--work-tree", wip_tree, "add", "-A", "-f"])?;
    git(&r, when, &["commit", "-q", "--allow-empty", "-m", &format!("wip {wip_rev}")])?;
    Ok((scratch, r))
}

pub fn run(args: &[String]) -> Result<()> {
    let base_tree = abs_dir(args, "--base-tree")?;
    let wip_tree = abs_dir(args, "--wip-tree")?;
    // tree-only by default: the scratch shas then stand for the trees, and nothing else enters
    let base_rev = crate::cli::arg(args, "--base-rev", "");
    let wip_rev = crate::cli::arg(args, "--wip-rev", "");
    let when = crate::cli::arg(args, "--when", "0");
    let named = !base_rev.is_empty() && !wip_rev.is_empty();
    let out = std::env::current_dir()?.join(need(args, "--out")?);
    let only = crate::cli::arg(args, "--only", "");
    let only = (!only.is_empty()).then_some(only.as_str());

    let (scratch, r) = scratch_repo("cut", &base_tree, &wip_tree, &base_rev, &wip_rev, &when)?;

    // the scratch commits are not the pinned ones: what cake cut says (a refusal, the plan, the report)
    // names the real revs, never the scratch shas
    let (sb, sw) = (cake_core::tree::rev(&r, "main")?, cake_core::tree::rev(&r, "wip")?);
    let real = |s: &str| {
        if named {
            s.replace(&sw, &wip_rev).replace(&sb, &base_rev)
        } else {
            s.to_string()
        }
    };
    let (text, rep, chained) = crate::derived_plan_only(&r, "main", "wip", None, only)
        .map_err(|e| anyhow::anyhow!("{}", real(&format!("{e:#}"))))?;
    let cut = cake_core::cut::Cut::parse(&text)?;
    if let Some(q) = only {
        if !cut.slices.iter().any(|s| s.id == q) {
            bail!("cake cut --only {q}: the plan derived from its records has no slice {q}");
        }
    }
    std::fs::create_dir_all(&out)?;
    std::fs::write(out.join("plan.toml"), real(&text))?;
    std::fs::write(
        out.join("report.json"),
        real(&serde_json::to_string_pretty(&json!({"report": rep, "chained": chained}))?) + "\n",
    )?;
    let fridge: String = cut.fridge.take.iter().map(|t| format!("{t}\n")).collect();
    std::fs::write(out.join("fridge"), fridge)?;
    if named {
        std::fs::write(
            out.join("inputs.json"),
            serde_json::to_string_pretty(&json!({"base": base_rev, "wip": wip_rev}))? + "\n",
        )?;
    }
    std::fs::write(out.join("base-tree"), git(&r, &when, &["rev-parse", "main^{tree}"])? + "\n")?;
    let slices = scratch.join("slices");
    let made = cake_core::tree::slice(&r, "main", "wip", &cut, &slices)?;
    match only {
        Some(q) => {
            let dir = slices.join(q.replace('/', "_"));
            std::fs::copy(dir.join("patch"), out.join("patch"))?;
            std::fs::copy(dir.join("tree"), out.join("tree"))?;
            // the slice as whole files over the base, for `cake apply` (jj-lib) to commit without a
            // patch tool
            let tree = made.iter().find(|(id, _)| id == q).map(|(_, t)| t.clone())
                .context("cake cut --only: the slice made no tree")?;
            write_changes(&r, &when, "main^{tree}", &tree, &out)?;
            if args.iter().any(|a| a == "--root") {
                let root = out.join("root");
                std::fs::create_dir_all(&root)?;
                let rs = root.to_str().context("root path")?;
                git(&r, &when, &["--work-tree", rs, "read-tree", &tree])?;
                git(&r, &when, &["--work-tree", rs, "checkout-index", "-a", "-f"])?;
            }
        }
        None => {
            let mut tsv = String::new();
            std::fs::create_dir_all(out.join("slices"))?;
            for (id, tree) in &made {
                let name = id.replace('/', "_");
                let to = out.join("slices").join(&name);
                std::fs::create_dir_all(&to)?;
                std::fs::copy(slices.join(&name).join("patch"), to.join("patch"))?;
                std::fs::copy(slices.join(&name).join("tree"), to.join("tree"))?;
                tsv += &format!("{id}\t{tree}\n");
            }
            std::fs::write(out.join("slices.tsv"), tsv)?;
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    for (id, tree) in &made {
        cake_core::redacted_eprintln!("{id}\t{tree}");
    }
    Ok(())
}

/// `cake apply --repo R --base REV --when SECS [--wip REV] [--prefix P] SLICE_DIR...`:
/// commit each slice (the out of `cake cut --only <q>`) onto its parent through jj-lib and point a
/// branch at it: `--prefix` + its id, else the plan's rule ([`cake_core::cut::Cut::branch_of`]:
/// its qual's tag with every `:` a `/`, so `quality:buy-credits` -> `quality/buy-credits`).
/// A slice's parent is the commit whose tree it was cut on (its `base-tree`): the base, or a slice
/// given before it, so a stack is applied bottom up. Prints `<branch>\t<commit>`.
/// Run `f` (which writes through jj-lib) and then remove the refs/jj/keep/<id> refs it left: jj-lib
/// keeps every commit it writes alive with one (and opening the repo writes an empty working-copy
/// commit), but cake leaves only the branches it was asked for. Keep refs there before stay.
fn without_new_keeps<T>(repo: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let keeps = || -> Result<Vec<String>> {
        Ok(git(repo, "0", &["for-each-ref", "--format=%(refname)", "refs/jj/keep/"])?
            .lines()
            .map(str::to_string)
            .collect())
    };
    let before = keeps()?;
    let out = f();
    for k in keeps()? {
        if !before.contains(&k) {
            git(repo, "0", &["update-ref", "-d", &k])?;
        }
    }
    out
}

pub fn apply(args: &[String]) -> Result<()> {
    let repo = std::fs::canonicalize(need(args, "--repo")?)?;
    let base = need(args, "--base")?;
    let when: i64 = need(args, "--when")?.parse().context("--when")?;
    // each slice's branch: --prefix + its id, else the plan's rule (Cut::branch_of: its qual's tag,
    // `:` to `/`; a slice with no qual is refused)
    let prefix = crate::cli::arg(args, "--prefix", "");
    let mut dirs = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i].starts_with("--") {
            i += 2;
            continue;
        }
        dirs.push(PathBuf::from(&args[i]));
        i += 1;
    }
    if dirs.is_empty() {
        bail!("cake apply: no slice directories given");
    }
    let wip = crate::cli::arg(args, "--wip", "");
    let made = without_new_keeps(&repo, || commit_slices(&repo, &base, &wip, when, &prefix, &dirs))?;
    for (branch, id) in made {
        cake_core::redacted_println!("{branch}\t{id}");
    }
    Ok(())
}

fn commit_slices(
    repo: &Path,
    base: &str,
    wip: &str,
    when: i64,
    prefix: &str,
    dirs: &[PathBuf],
) -> Result<Vec<(String, String)>> {
    let jj = jj_verbs::Jj::open(repo)?;
    let mut made: Vec<(String, String)> = Vec::new();
    // (tree id, commit) a slice may stand on: the base, then each slice as it is made
    let tree_of = |c: &str| git(repo, "0", &["rev-parse", &format!("{c}^{{tree}}")]);
    let mut on: Vec<(String, String)> = vec![(tree_of(base)?, base.to_string())];
    for d in dirs {
        let want = std::fs::read_to_string(d.join("base-tree"))
            .with_context(|| format!("cake apply: no base-tree in {}", d.display()))?;
        let Some((_, parent)) = on.iter().find(|(t, _)| *t == want.trim()).cloned() else {
            bail!(
                "cake apply: {} was cut on tree {}, which is neither base {base}'s nor a slice's given before it",
                d.display(),
                want.trim()
            );
        };
        let wip = if wip.is_empty() { "?" } else { wip };
        let plan = std::fs::read_to_string(d.join("plan.toml"))?;
        let cut = cake_core::cut::Cut::parse(&plan)
            .with_context(|| format!("cake apply: {}", d.display()))?;
        let [s] = cut.slices.as_slice() else {
            bail!("cake apply: {} is not one slice (cut it with cake cut --only)", d.display());
        };
        let files = read_changes(d)?;
        let branch = if prefix.is_empty() {
            cut.branch_of(&s.id)?
        } else {
            format!("{prefix}{}", s.id)
        };
        let msg = format!("{}\n\nSlice {} of wip {wip}, cut by cake on {parent}.\n", s.id, s.id);
        let id = jj.commit_files(&parent, &files, &msg, when, &branch)?;
        on.push((tree_of(&id)?, id.clone()));
        made.push((branch, id));
    }
    Ok(made)
}

/// `cake tidy --base-tree DIR --wip-tree DIR --out DIR [--fmt 'GLOB=CMD']...`: run pinned
/// formatters over the batter's own paths and say what they changed. Each `--fmt` runs `CMD` (in
/// `sh`, from the tree's root) with the batter paths `GLOB` matches appended; a path the batter
/// deletes is never passed. It never runs on a slice: the cut reads the tidied tree.
///
/// `$out`: `tree/` (the wip tree, tidied), `changes` and `files/` (what tidy changed, whole files
/// over the wip, for `cake tidy-apply`), `batter` (the paths base..wip changes), `outside` (paths
/// tidy changed that the batter does not: invariant, must be empty) and `again` (paths a second
/// run of the same formatters changes in the tidied tree: invariant, must be empty). It exits 0
/// either way; the flake's checks gate on these files.
pub fn tidy(args: &[String]) -> Result<()> {
    let base_tree = abs_dir(args, "--base-tree")?;
    let wip_tree = abs_dir(args, "--wip-tree")?;
    let out = std::env::current_dir()?.join(need(args, "--out")?);
    let when = "0";
    let mut fmts = Vec::new();
    for (i, a) in args.iter().enumerate() {
        if a == "--fmt" {
            let v = args.get(i + 1).context("--fmt needs GLOB=CMD")?;
            let (g, c) = v.split_once('=').context("--fmt is GLOB=CMD")?;
            fmts.push((g.to_string(), c.to_string()));
        }
    }
    let (scratch, r) = scratch_repo("tidy", &base_tree, &wip_tree, "base", "wip", when)?;
    let lines = |s: String| -> Vec<String> { s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect() };
    let batter = lines(git(&r, when, &["diff-tree", "-r", "--no-renames", "--name-only", "main", "wip"])?);
    let present = lines(git(&r, when, &["diff-tree", "-r", "--no-renames", "--name-only", "--diff-filter=d", "main", "wip"])?);

    let copy = |from: &str, to: &Path| -> Result<()> {
        let _ = std::fs::remove_dir_all(to);
        std::fs::create_dir_all(to)?;
        let st = cake_core::seal::status_redacted(
            cake_core::pinned_tools::sealed_cp()?.arg("-R").arg(format!("{from}/.")).arg(to),
        )?;
        let st2 = cake_core::seal::status_redacted(cake_core::pinned_tools::sealed_chmod()?.args(["-R", "u+w"]).arg(to))?;
        if !st.success() || !st2.success() {
            bail!("copy {from} to {}", to.display());
        }
        Ok(())
    };
    let format = |dir: &Path| -> Result<()> {
        for (g, cmd) in &fmts {
            let paths: Vec<&String> = present.iter().filter(|p| cake_core::resolve::glob(g, p)).collect();
            if paths.is_empty() {
                continue;
            }
            let o = cake_core::pinned_tools::plan_sh()?
                .arg("-c")
                .arg(format!("{cmd} \"$@\""))
                .arg("cake-tidy")
                .args(&paths)
                .current_dir(dir)
                .output()?;
            if !o.status.success() {
                bail!("cake tidy: {cmd} failed: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            }
        }
        Ok(())
    };
    let commit = |dir: &Path, branch: &str, from: &str| -> Result<()> {
        let d = dir.to_str().context("dir")?;
        git(&r, when, &["branch", "-f", branch, from])?;
        git(&r, when, &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])?;
        git(&r, when, &["read-tree", from])?;
        git(&r, when, &["--work-tree", d, "add", "-A", "-f"])?;
        git(&r, when, &["commit", "-q", "--allow-empty", "-m", branch])?;
        Ok(())
    };

    let tree = out.join("tree");
    copy(&wip_tree, &tree)?;
    format(&tree)?;
    commit(&tree, "tidy", "wip")?;
    let changed = write_changes(&r, when, "wip^{tree}", "tidy^{tree}", &out)?;
    let outside: Vec<&String> = changed.iter().filter(|p| !batter.contains(p)).collect();

    let again_dir = scratch.join("again");
    copy(tree.to_str().context("tree")?, &again_dir)?;
    format(&again_dir)?;
    commit(&again_dir, "again", "tidy")?;
    let again = lines(git(&r, when, &["diff-tree", "-r", "--no-renames", "--name-only", "tidy", "again"])?);

    let list = |v: &[&String]| v.iter().map(|p| format!("{p}\n")).collect::<String>();
    std::fs::write(out.join("batter"), list(&batter.iter().collect::<Vec<_>>()))?;
    std::fs::write(out.join("outside"), list(&outside))?;
    std::fs::write(out.join("again"), list(&again.iter().collect::<Vec<_>>()))?;
    let _ = std::fs::remove_dir_all(&scratch);
    cake_core::redacted_eprintln!(
        "cake tidy: {} batter paths, tidy changed {}, outside the batter {}, a second run changes {}",
        batter.len(), changed.len(), outside.len(), again.len()
    );
    Ok(())
}

/// `cake tidy-apply --repo R --wip REV --base REV --branch B DIR`: squash a `cake tidy` out (DIR)
/// into the batter: the wip commit rewritten through jj-lib with tidy's files, same parent (the
/// base), author and message, unsigned, and branch B moved to it. Refuses a wip that is not one
/// commit on the base. Nothing to tidy leaves the wip as it is.
pub fn tidy_apply(args: &[String]) -> Result<()> {
    let repo = std::fs::canonicalize(need(args, "--repo")?)?;
    let wip = need(args, "--wip")?;
    let base = need(args, "--base")?;
    let branch = need(args, "--branch")?;
    let dir = args.last().map(PathBuf::from).context("cake tidy-apply: no tidy directory")?;
    // the two invariants: tidy changes only paths the batter changes, and a second run changes nothing
    for (f, what) in [("outside", "changes paths the batter does not"), ("again", "is not idempotent: a second run changes")] {
        let paths = std::fs::read_to_string(dir.join(f)).with_context(|| format!("cake tidy-apply: no {f} in {}", dir.display()))?;
        if !paths.trim().is_empty() {
            bail!("cake tidy-apply: tidy {what}: {}", paths.split_whitespace().collect::<Vec<_>>().join(", "));
        }
    }
    let files = read_changes(&dir)?;
    let id = without_new_keeps(&repo, || {
        let jj = jj_verbs::Jj::open(&repo)?;
        if jj.parents_of(&wip)? != [base.clone()] {
            bail!("cake tidy-apply: wip {wip} is not exactly one commit on base {base}");
        }
        jj.retree(&wip, &files, &branch)
    })?;
    cake_core::redacted_println!("{branch}\t{id}");
    Ok(())
}
