//! A slice's PR body, derived from the repo: nothing is copied from a hand-kept record.
//!
//! Sources: the commits in `base..wip` that change only this slice's files (their messages are the
//! prose: the lead commit's subject is the title, the commit bodies the text), the cut (the stack
//! position, the base, the files and their sizes, from the slice trees `cake ice` makes), the Rust
//! tests the slice adds (`#[test]` and `#[tokio::test]` functions in its added lines), and the
//! claims the plan owns (`proves`). A squashed wip (one commit across every slice) gives no prose:
//! the body says so instead of inventing it.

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
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let (a, d, p) = (it.next()?, it.next()?, it.next()?);
            Some(FileStat {
                path: p.to_string(),
                added: a.parse().ok(),
                deleted: d.parse().ok(),
            })
        })
        .collect())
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

/// More files than this are summed by directory instead of listed.
const FILE_ROWS: usize = 40;

fn n(v: Option<u64>) -> String {
    v.map_or("bin".to_string(), |x| x.to_string())
}

/// The PR body: prose from the commits, then the stack, files, tests and claims.
pub fn body(f: &Facts, place: &Place, proves: &[String]) -> String {
    let mut b = String::new();
    match f.commits.as_slice() {
        [] => {
            b += "_No commit in the wip changes only this slice's files, so there is no prose: split the wip into one commit per slice and describe each._\n"
        }
        [c] if c.body.is_empty() => {}
        [c] => {
            b += &c.body;
            b += "\n";
        }
        cs => {
            for c in cs {
                b += &format!("### {}\n\n", c.subject);
                if !c.body.is_empty() {
                    b += &format!("{}\n\n", c.body);
                }
            }
        }
    }
    b += &sections(f, place);
    if !proves.is_empty() {
        b += "\n## Proves\n\n";
        for p in proves {
            b += &format!("- {p}\n");
        }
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

/// The body's stack, files and tests: what the slice's selectors resolve to.
pub fn sections(f: &Facts, place: &Place) -> String {
    let mut b = String::new();
    b += &format!(
        "\n## Stack\n\n{} of {} · into `{}`",
        place.n, place.m, place.into
    );
    if let Some(a) = &place.above {
        b += &format!(" · under `{a}`");
    }
    b += "\n";
    let (adds, dels) = f.files.iter().fold((0, 0), |(a, d), s| {
        (a + s.added.unwrap_or(0), d + s.deleted.unwrap_or(0))
    });
    b += &format!(
        "\n## Files\n\n{} file(s), +{adds} −{dels}\n\n",
        f.files.len()
    );
    if f.files.len() <= FILE_ROWS {
        b += "| File | + | − |\n|---|--:|--:|\n";
        for s in &f.files {
            b += &format!("| `{}` | {} | {} |\n", s.path, n(s.added), n(s.deleted));
        }
    } else {
        // by top two path components
        let mut dirs: Vec<(String, usize, u64, u64)> = vec![];
        for s in &f.files {
            let d: String = s.path.split('/').take(2).collect::<Vec<_>>().join("/");
            match dirs.iter_mut().find(|x| x.0 == d) {
                Some(x) => {
                    x.1 += 1;
                    x.2 += s.added.unwrap_or(0);
                    x.3 += s.deleted.unwrap_or(0);
                }
                None => dirs.push((d, 1, s.added.unwrap_or(0), s.deleted.unwrap_or(0))),
            }
        }
        b += "| Path | Files | + | − |\n|---|--:|--:|--:|\n";
        for (d, k, a, x) in dirs {
            b += &format!("| `{d}` | {k} | {a} | {x} |\n");
        }
    }
    b += "\n## Tests\n\n";
    if f.tests.is_empty() {
        b += "No test functions added.\n";
    } else {
        for t in &f.tests {
            b += &format!("- `{}` (`{}`)\n", t.name, t.file);
        }
    }
    b
}
