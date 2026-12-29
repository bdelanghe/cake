//! `.qual` files in a flatten: append-only records, one JSON object on each line.
//!
//! When both sides of a merge appended lines, git sees two edits at one place and conflicts, though
//! nothing is in dispute. The flatten settles that itself, by the rule `cake stand --merge` already
//! has ([`super::merge::keep_both`]), and only when it can be shown that no record is lost or
//! invented: a file whose name is exactly `.qual`, a regular file of one mode on both sides; every
//! line the base had is still on both sides (a line one side removed or changed is that side's
//! decision, and a person's to weigh); and every line of the result is a JSON object. Anything
//! else stays the conflict git made of it.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::merge::{keep_both, lines_of};
use super::{Side, git, nul, run, run_env};

fn is_qual(path: &str) -> bool {
    path.rsplit('/').next() == Some(".qual")
}

/// Both sides' records as one file, or `None` when the conflict is a real one.
fn union(base: &[u8], ours: &[u8], theirs: &[u8]) -> Option<Vec<u8>> {
    let (o, t) = (lines_of(ours), lines_of(theirs));
    let so: HashSet<&[u8]> = o.iter().copied().collect();
    let st: HashSet<&[u8]> = t.iter().copied().collect();
    if lines_of(base)
        .iter()
        .any(|l| !so.contains(l) || !st.contains(l))
    {
        return None;
    }
    let text = keep_both(base, ours, theirs);
    // checked on the result, not argued from how it was made
    let got = lines_of(&text);
    let sg: HashSet<&[u8]> = got.iter().copied().collect();
    let whole = o.iter().chain(t.iter()).all(|l| sg.contains(l));
    let json = got
        .iter()
        .all(|l| serde_json::from_slice::<Map<String, Value>>(l).is_ok());
    (whole && json).then_some(text)
}

fn blob(repo: &Path, oid: &str) -> Result<Vec<u8>> {
    let o = run(repo, &["cat-file", "blob", oid])?;
    if !o.ok {
        bail!("git cat-file blob {oid}: {}", o.err.trim());
    }
    Ok(o.raw)
}

/// The `.qual` conflicts of the merge `tree` settled: the tree with those files whole, the
/// conflicts that remain, and the paths settled. Writes objects only.
pub(super) fn settle(
    repo: &Path,
    tree: String,
    sides: Vec<Side>,
) -> Result<(String, Vec<Side>, Vec<String>)> {
    let mut left = vec![];
    let mut fixes: Vec<(String, String, String)> = vec![]; // path, mode, blob
    for s in sides {
        let (Some(ours), Some(theirs), Some(mode)) = (&s.wip, &s.stand, &s.wip_mode) else {
            left.push(s);
            continue;
        };
        if !is_qual(&s.path)
            || !(s.kind == "content" || s.kind == "add/add")
            || !(mode == "100644" || mode == "100755")
            || s.stand_mode.as_ref() != Some(mode)
        {
            left.push(s);
            continue;
        }
        let base = match &s.base {
            Some(b) => blob(repo, b)?,
            None => vec![],
        };
        let Some(text) = union(&base, &blob(repo, ours)?, &blob(repo, theirs)?) else {
            left.push(s);
            continue;
        };
        let o = run_env(repo, &["hash-object", "-w", "--stdin"], &[], Some(&text))?;
        if !o.ok {
            bail!("git hash-object: {}", o.err.trim());
        }
        let mode = mode.clone();
        fixes.push((s.path, mode, o.out.trim().to_string()));
    }
    if fixes.is_empty() {
        return Ok((tree, left, vec![]));
    }
    let dir = tempfile::tempdir()?;
    let index = dir.path().join("index").to_string_lossy().to_string();
    let env = [("GIT_INDEX_FILE", index.as_str())];
    let step = |args: &[&str]| -> Result<String> {
        let r = run_env(repo, args, &env, None)?;
        if !r.ok {
            bail!("git {}: {}", args.join(" "), r.err.trim());
        }
        Ok(r.out.trim().to_string())
    };
    step(&["read-tree", &tree])?;
    for (path, mode, blob) in &fixes {
        step(&[
            "update-index",
            "--cacheinfo",
            &format!("{mode},{blob},{path}"),
        ])?;
    }
    let whole = step(&["write-tree"])?;
    // only the settled files differ from git's merge
    let mut want: Vec<String> = fixes.into_iter().map(|f| f.0).collect();
    want.sort();
    let mut got = nul(&git(
        repo,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            &tree,
            &whole,
        ],
    )?);
    got.sort();
    if got != want {
        bail!(
            "the merge with its .qual files settled differs from git's in {got:?}, not only in {want:?}: nothing was moved"
        );
    }
    Ok((whole, left, want))
}

#[cfg(test)]
mod tests {
    use super::{is_qual, union};

    fn u(base: &str, ours: &str, theirs: &str) -> Option<String> {
        union(base.as_bytes(), ours.as_bytes(), theirs.as_bytes())
            .map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn only_a_file_named_exactly_so() {
        assert!(is_qual(".qual") && is_qual("a/b/.qual"));
        assert!(!is_qual("a.qual") && !is_qual(".qual/x") && !is_qual("a/.quality"));
    }

    #[test]
    fn records_appended_on_both_sides_are_all_kept_once() {
        let ours = "{\"n\":1}\n{\"n\":2}\n{\"n\":4}\n";
        let theirs = "{\"n\":1}\n{\"n\":3}\n{\"n\":4}\n";
        assert_eq!(
            u("{\"n\":1}\n", ours, theirs).unwrap(),
            "{\"n\":1}\n{\"n\":3}\n{\"n\":4}\n{\"n\":2}\n"
        );
        // a new file on both sides, and a last line without its newline
        assert_eq!(
            u("", "{\"n\":2}", "{\"n\":3}").unwrap(),
            "{\"n\":3}\n{\"n\":2}\n"
        );
    }

    #[test]
    fn a_removed_or_changed_line_is_not_settled() {
        let b = "{\"n\":1}\n";
        assert_eq!(u(b, "{\"n\":2}\n", "{\"n\":1}\n{\"n\":3}\n"), None);
        assert_eq!(u(b, "{\"n\":1}\n{\"n\":2}\n", "{\"n\":3}\n"), None);
    }

    #[test]
    fn a_line_that_is_not_a_json_object_is_not_settled() {
        for bad in ["nonsense", "7", "", "<<<<<<< x", "{\"n\":"] {
            assert_eq!(u("", &format!("{bad}\n{{}}\n"), "{\"n\":3}\n"), None, "{bad:?}");
        }
    }
}
