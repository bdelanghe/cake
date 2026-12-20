//! `cake red <kind> <loc> <msg> [--selector <name>]` (docs/qualifier.md, "Red"; docs/selectors.md,
//! build step 2): record what must become true before the code exists. qualifier hashes the file
//! it records on, so the record is made on the base: in a worktree of the base branch, where one
//! commit then holds the `.qual` alone. With `--selector`, a selector for the item at the location
//! goes into the same commit; at the base its selection is empty (red), and it grows as the wip
//! changes that item. The commit is local: nothing is pushed.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::selector::{self, Item, Lang, Selector};
use crate::stand::{Scratch, worktrees};
use crate::tree::git;

/// What `cake red` committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Red {
    pub kind: String,
    pub loc: String,
    /// The base branch it committed onto, its commit before, and the new one.
    pub branch: String,
    pub was: String,
    pub commit: String,
    /// The qualifier record's id; a new record is its own origin.
    pub record: String,
    /// What the commit adds or changes: the `.qual` file(s), then the selector file.
    pub files: Vec<String>,
    pub selector: Option<NewSelector>,
}

/// The selector `--selector` wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewSelector {
    pub name: String,
    /// `cake/selectors/<name>.toml`
    pub file: String,
    /// The item at the location, as its kind and name: `function_item retry_budget`.
    pub item: String,
    /// Its lines at the base, 1-based and inclusive.
    pub lines: (usize, usize),
    pub lang: String,
    pub path: String,
    pub query: String,
}

impl Red {
    pub fn text(&self) -> String {
        let short = |s: &str| s.get(..12).unwrap_or(s).to_string();
        let mut out = format!(
            "recorded {} at {} in a worktree of {}: record {}\n",
            self.kind,
            self.loc,
            self.branch,
            short(&self.record)
        );
        for f in &self.files {
            match &self.selector {
                Some(s) if &s.file == f => {
                    out += &format!(
                        "  {f}: finds {} in {} (lines {}-{} at the base); empty until the wip changes it (red)\n",
                        s.item, s.path, s.lines.0, s.lines.1
                    )
                }
                _ => out += &format!("  {f}\n"),
            }
        }
        out + &format!(
            "committed {} onto {} (was {}); nothing pushed\n",
            short(&self.commit),
            self.branch,
            short(&self.was)
        )
    }
}

/// `path`, `path:N` or `path:N:M`, qualifier's location (a `.col` after a line is dropped): the
/// path, and its lines when it has any.
pub fn location(loc: &str) -> (String, Option<(usize, usize)>) {
    let line = |s: &str| {
        s.split('.')
            .next()?
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
    };
    if let Some((rest, end)) = loc.rsplit_once(':')
        && let Some(e) = line(end)
    {
        if let Some((path, start)) = rest.rsplit_once(':')
            && let Some(s) = line(start)
        {
            return (path.to_string(), Some((s.min(e), s.max(e))));
        }
        return (rest.to_string(), Some((e, e)));
    }
    (loc.to_string(), None)
}

/// A TOML basic string.
fn basic(s: &str) -> Result<String> {
    if s.chars().any(char::is_control) {
        bail!("{s:?} has a control character");
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// What `--selector <name>` will write, worked out before anything is recorded, so that a
/// refusal leaves nothing behind: its file, and the item at `loc` in the base.
fn plan_selector(
    repo: &Path,
    branch: &str,
    was: &str,
    loc: &str,
    name: &str,
) -> Result<(String, Lang, String, Item)> {
    selector::check_name(name)?;
    let file = format!("{}/{name}.toml", selector::DIR);
    if git(repo, &["cat-file", "-e", &format!("{was}:{file}")], &[], None).is_ok() {
        bail!("selector {name}: {file} is already in {branch}");
    }
    let hint = format!("record without --selector and write {file} by hand");
    let (path, lines) = location(loc);
    let Some((from, to)) = lines else {
        bail!(
            "--selector finds the item at a line: give the location as path:N or path:N:M, not {loc:?}"
        );
    };
    let lang = Lang::of(&path).ok_or_else(|| anyhow!("no grammar reads {path}: {hint}"))?;
    if lang.tags().is_none() {
        bail!(
            "the {} grammar ships no tags query, so cake cannot name the item at {loc}: {hint}",
            lang.name()
        );
    }
    let src = git(repo, &["show", &format!("{was}:{path}")], &[], None)
        .map_err(|_| anyhow!("{path} is not in {branch}, so it has no item at {loc}: {hint}"))?;
    let item = selector::item_at(lang, &src, from, to)?.ok_or_else(|| {
        anyhow!(
            "no item holds {loc} in {branch} (an item is a definition of the grammar's tags query): {hint}"
        )
    })?;
    Ok((file, lang, path, item))
}

/// Record `kind` at `loc` with `msg` in a worktree of the base `branch`, and commit the `.qual`
/// alone onto it; with `selector`, also write that selector, for the item at `loc`, into the same
/// commit. `qualifier` is the qualifier CLI to run. Nothing is pushed.
pub fn red(
    repo: &Path,
    branch: &str,
    kind: &str,
    loc: &str,
    msg: &str,
    selector: Option<&str>,
    qualifier: &str,
) -> Result<Red> {
    let was = git(
        repo,
        &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}^{{commit}}")],
        &[],
        None,
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
    .ok_or_else(|| {
        anyhow!(
            "cake red commits onto the base branch, and {branch:?} is not a local branch (refs/heads/{branch})"
        )
    })?;
    if let Some(w) = worktrees(repo)?
        .into_iter()
        .find(|w| w.branch.as_deref() == Some(branch))
    {
        bail!(
            "cake red commits onto {branch} in a worktree of its own, and the worktree at {} has {branch} checked out: check out the wip there first",
            w.path
        );
    }
    let planned = match selector {
        Some(name) => Some((name, plan_selector(repo, branch, &was, loc, name)?)),
        None => None,
    };

    // a worktree of the base branch, removed when this returns
    let wt = Scratch::on(repo, branch)
        .with_context(|| format!("cake red: a worktree of {branch}"))?;
    // The qualifier CLI is a program the caller names (a bare name is looked up once on the
    // caller's PATH; a path must be absolute). Passed back in from the caller's environment:
    // HOME, PATH, TMPDIR, LANG, LC_ALL; nothing else (no token, no GIT_*).
    let qualifier_path = if qualifier.contains('/') {
        std::path::PathBuf::from(qualifier)
    } else {
        crate::pinned_tools::caller_named_on_path(qualifier)?
    };
    let out = crate::pinned_tools::caller_named(
        &qualifier_path,
        &["HOME", "PATH", "TMPDIR", "LANG", "LC_ALL"],
    )?
        .args(["record", kind, loc, msg, "--format", "json"])
        .current_dir(&wt.path)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run {qualifier}: cake red records through the qualifier CLI"))?;
    if !out.status.success() {
        bail!(
            "{qualifier} record {kind} {loc}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let printed = String::from_utf8_lossy(&out.stdout);
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let record = printed
        .lines()
        .find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            v.get("id")?.as_str().map(str::to_string)
        })
        .filter(|id| hex(id))
        .ok_or_else(|| {
            anyhow!(
                "{qualifier} record printed no record id (64 hex digits): {}",
                printed.trim()
            )
        })?;

    // what it wrote: .qual files, and nothing else
    let status = git(
        &wt.path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        &[],
        None,
    )?;
    let mut files: Vec<String> = status
        .split('\0')
        .filter_map(|e| e.get(3..))
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    files.sort();
    let other: Vec<&str> = files
        .iter()
        .map(String::as_str)
        .filter(|f| !f.rsplit('/').next().is_some_and(|n| n.ends_with(".qual")))
        .collect();
    if !other.is_empty() {
        bail!(
            "{qualifier} record changed {}, which is not a .qual file: nothing committed",
            other.join(", ")
        );
    }
    if files.is_empty() {
        bail!("{qualifier} record wrote no .qual file: nothing committed");
    }

    // the selector beside it
    let selector = match planned {
        None => None,
        Some((name, (file, lang, path, item))) => {
            let query = item.query();
            let text = format!(
                "name = {}\nrecord = {}\n\n[[find]]\nengine = {}\nlang = {}\nquery = '''{query}'''\npaths = {}\n",
                basic(name)?,
                basic(&record)?,
                basic(selector::ENGINE)?,
                basic(lang.name())?,
                basic(&path)?
            );
            Selector::parse(name, &text).context("cake red: the selector it would write")?;
            std::fs::create_dir_all(wt.path.join(selector::DIR))?;
            std::fs::write(wt.path.join(&file), &text)?;
            files.push(file.clone());
            Some(NewSelector {
                name: name.to_string(),
                file,
                item: format!("{} {}", item.kind, item.name),
                lines: item.lines,
                lang: lang.name().to_string(),
                path,
                query,
            })
        }
    };

    // one commit holding them alone, on the branch
    let mut add = vec!["add", "--"];
    add.extend(files.iter().map(String::as_str));
    git(&wt.path, &add, &[], None)?;
    let mut message = format!("red: {msg}\n\n{kind} at {loc}, recorded on {branch}: qualifier record {record}\n");
    if let Some(s) = &selector {
        message += &format!(
            "selector {}: finds {} in {}, empty until the code changes\n",
            s.name, s.item, s.path
        );
    }
    // the sealed git reads no global config: the account's own name and email ride as -c
    let who = crate::pinned_tools::account_identity_args(&wt.path)?;
    let who: Vec<&str> = who.iter().map(String::as_str).collect();
    git(
        &wt.path,
        &[who.as_slice(), &["commit", "-q", "-m", message.as_str()][..]].concat(),
        &[],
        None,
    )?;
    let commit = git(&wt.path, &["rev-parse", "HEAD"], &[], None)?
        .trim()
        .to_string();
    drop(wt);
    Ok(Red {
        kind: kind.to_string(),
        loc: loc.to_string(),
        branch: branch.to_string(),
        was,
        commit,
        record,
        files,
        selector,
    })
}
