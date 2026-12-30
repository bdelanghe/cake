//! A slice's PR body, derived from the repo: nothing is copied from a hand-kept record.
//!
//! Sources: the commits in `base..wip` that change only this slice's files (their messages are the
//! prose: the lead commit's subject is the title, the commit bodies the text). The body says only
//! what the slice makes true: never the files, tests or mechanics (implementation) nor check results
//! (proof). The facts keep those for the cut and the gate. A squashed wip (one commit across every
//! slice) gives no prose, so the body is empty rather than invented.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::tree::git;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Commit {
    pub id: String,
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileStat {
    pub path: String,
    /// `None` for a binary file
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    /// a `<file>.qual` changed in annotations alone: the claim, not the change
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub records: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Test {
    pub name: String,
    pub file: String,
}

/// What the repo says about one slice.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Facts {
    pub slice: String,
    pub commits: Vec<Commit>,
    pub files: Vec<FileStat>,
    pub tests: Vec<Test>,
}

/// Where the slice's PR sits: `n` of `m` in its stack, opened into `into`, with `above` (the next
/// slice's branch) on top of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub n: usize,
    pub m: usize,
    pub into: String,
    pub above: Option<String>,
}

fn numstat(repo: &Path, from: &str, to: &str) -> Result<Vec<FileStat>> {
    let out = git(
        repo,
        &["diff", "--no-renames", "--numstat", from, to],
        &[],
        None,
    )?;
    let mut files: Vec<FileStat> = out
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let (a, d, p) = (it.next()?, it.next()?, it.next()?);
            Some(FileStat {
                path: p.to_string(),
                added: a.parse().ok(),
                deleted: d.parse().ok(),
                records: false,
            })
        })
        .collect();
    // git quotes a name with a special byte here; the units have it plain
    let name = |f: &FileStat| crate::diff::name(&f.path);
    if files.iter().any(|f| crate::qual::may_hold_records(&name(f))) {
        let records = crate::qual::record_files(&crate::tree::units(repo, from, to)?);
        for f in &mut files {
            f.records = records.contains(&name(f));
        }
    }
    Ok(files)
}

/// The Rust test functions on added lines of `from..to`.
fn added_tests(repo: &Path, from: &str, to: &str) -> Result<Vec<Test>> {
    let out = git(repo, &["diff", "--no-renames", "-U0", from, to], &[], None)?;
    let mut tests = vec![];
    let mut file = String::new();
    let mut pending = false;
    for l in out.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            file = p.strip_prefix("b/").unwrap_or(p).to_string();
            pending = false;
            continue;
        }
        let Some(added) = l.strip_prefix('+') else {
            pending = false;
            continue;
        };
        let t = added.trim();
        if t.starts_with("#[test]") || t.starts_with("#[tokio::test") {
            pending = true;
        } else if pending && let Some(rest) = t.split_once("fn ").map(|(_, r)| r) {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                tests.push(Test {
                    name,
                    file: file.clone(),
                });
            }
            pending = false;
        } else if !t.starts_with("#[") {
            pending = false;
        }
    }
    Ok(tests)
}

/// The commits of `base..wip`, oldest first.
fn commits(repo: &Path, base: &str, wip: &str) -> Result<Vec<(Commit, Vec<String>)>> {
    let ids = git(
        repo,
        &["rev-list", "--reverse", &format!("{base}..{wip}")],
        &[],
        None,
    )?;
    let mut out = vec![];
    for id in ids.lines().filter(|l| !l.is_empty()) {
        let msg = git(repo, &["log", "-1", "--format=%B", id], &[], None)?;
        let (subject, body) = msg.split_once('\n').unwrap_or((&msg, ""));
        let files = git(
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "--root",
                id,
            ],
            &[],
            None,
        )?;
        out.push((
            Commit {
                id: id.to_string(),
                subject: subject.trim().to_string(),
                body: body.trim().to_string(),
            },
            files.lines().map(str::to_string).collect(),
        ));
    }
    Ok(out)
}

/// The facts of every slice. `steps` are `cake ice`'s (owner, tree) in order; the fridge is skipped.
/// A commit belongs to the first slice whose files hold all of its files outside the fridge.
pub fn facts(repo: &Path, base: &str, wip: &str, steps: &[(String, String)]) -> Result<Vec<Facts>> {
    let mut prev = format!("{}^{{tree}}", crate::tree::rev(repo, base)?);
    let mut out: Vec<Facts> = vec![];
    let mut fridge: Vec<String> = vec![];
    for (owner, tree) in steps {
        if owner == "fridge" {
            fridge = numstat(repo, &prev, tree)?
                .into_iter()
                .map(|s| s.path)
                .collect();
            continue;
        }
        out.push(Facts {
            slice: owner.clone(),
            commits: vec![],
            files: numstat(repo, &prev, tree)?,
            tests: added_tests(repo, &prev, tree)?,
        });
        prev = tree.clone();
    }
    for (c, mut files) in commits(repo, base, wip)? {
        // what the fridge holds is never served, so it does not decide whose commit this is
        files.retain(|p| !fridge.contains(p));
        // a `wip:` or `HOLD` commit is private by its own description (toolpath's pr/cut.sh sets
        // git.private-commits to exactly these): never a PR's prose
        if files.is_empty() || c.subject.starts_with("wip:") || c.subject.starts_with("HOLD") {
            continue;
        }
        if let Some(f) = out
            .iter_mut()
            .find(|f| files.iter().all(|p| f.files.iter().any(|s| &s.path == p)))
        {
            f.commits.push(c);
        }
    }
    Ok(out)
}

/// The lead commit's subject, else `fallback` (the plan's title).
pub fn title(f: &Facts, fallback: &str) -> String {
    f.commits
        .first()
        .map(|c| c.subject.clone())
        .unwrap_or_else(|| fallback.to_string())
}

/// The PR body when no qualifier record renders it: the commits' prose and nothing else. It states
/// what the slice makes true, never how it is built or how it was checked, so no stack counter, file
/// table, test list, claim list or per-commit header: those are implementation and proof. A squashed
/// wip gives no prose and so an empty body, which is better than an invented one.
pub fn body(f: &Facts) -> String {
    let paras: Vec<String> = f
        .commits
        .iter()
        .map(|c| {
            c.body
                .lines()
                .filter(|l| !l.starts_with('#'))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        })
        .filter(|p| !p.is_empty())
        .collect();
    let mut b = paras.join("\n\n");
    if !b.is_empty() {
        b.push('\n');
    }
    sign(b)
}

/// The last line of every PR body cake serves, whichever way the body was rendered: with the
/// `cake` label and the `pr/*` branch, how a reader (or a search) tells cake's pull requests from
/// anyone else's. A comment, so it never shows in the rendered body.
pub const MARKER: &str =
    "<!-- derived by cake serve pr from the commits and the cut: change those, not this body -->";

/// `body` with [`MARKER`] as its last line, after a newline (a blank line when `body` ends with one,
/// as both renderers' bodies do).
pub fn sign(mut body: String) -> String {
    body.push('\n');
    body.push_str(MARKER);
    body.push('\n');
    body
}

/// `body` without the [`MARKER`] line [`sign`] put last: the text a person reads, for a page that
/// shows the body as text rather than rendering it the way GitHub does. Unsigned bodies come back as
/// they are.
pub fn unsign(body: &str) -> &str {
    body.strip_suffix('\n')
        .and_then(|b| b.strip_suffix(MARKER))
        .and_then(|b| b.strip_suffix('\n'))
        .unwrap_or(body)
}
