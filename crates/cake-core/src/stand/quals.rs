//! `.qual` files in a flatten: append-only records, one JSON object on each line.
//!
//! When both sides of a merge appended lines, git sees two edits at one place and conflicts, though
//! nothing is in dispute. The flatten settles that itself, by the rule `cake stand --merge` already
//! has ([`super::merge::keep_both`]), and only when it can be shown that no record is lost or
//! invented: a file whose name is exactly `.qual`, a regular file of one mode on both sides; every
//! line the base had is still on both sides (a line one side removed or changed is that side's
//! decision, and a person's to weigh); and every line of the result is a JSON object. Anything
//! else stays the conflict git made of it.
//!
//! Where git merges such a file (any `*.qual`) without a conflict, as it does under `merge=union`,
//! a record both sides added can come out twice. The extra copy is dropped ([`undouble`]), and
//! nothing else is.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::merge::{keep_both, lines_of};
use super::{Side, git, mode_at, nul, run, run_env};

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

/// `merged` without the copies of the stand's (`theirs`) records that the merge added: a line goes
/// only when it is a JSON object, the stand has it byte for byte, and `merged` holds it more often
/// than either side does. The stand's own lines stay, in the stand's order. `None` when there is
/// nothing to drop, or when `merged` does not hold the stand's lines in that order.
fn undouble(ours: &[u8], theirs: &[u8], merged: &[u8]) -> Option<Vec<u8>> {
    fn counts<'a>(ls: &[&'a [u8]]) -> HashMap<&'a [u8], usize> {
        let mut n: HashMap<&[u8], usize> = HashMap::new();
        for l in ls {
            *n.entry(*l).or_default() += 1;
        }
        n
    }
    let (mut t, m) = (lines_of(theirs), lines_of(merged));
    let (no, nt, mut left) = (counts(&lines_of(ours)), counts(&t), counts(&m));
    t.retain(|l| left.contains_key(l));
    let mut stands = t.into_iter().peekable();
    let mut extra: HashSet<usize> = HashSet::new();
    for (i, l) in m.iter().enumerate() {
        if stands.next_if_eq(l).is_some() {
            continue;
        }
        let most = nt.get(l).max(no.get(l)).copied().unwrap_or(0);
        if nt.contains_key(l)
            && left[l] > most
            && serde_json::from_slice::<Map<String, Value>>(l).is_ok()
        {
            extra.insert(i);
            *left.get_mut(l)? -= 1;
        }
    }
    if extra.is_empty() || stands.next().is_some() {
        return None;
    }
    let mut out = vec![];
    for (i, l) in merged.split_inclusive(|c| *c == b'\n').enumerate() {
        if !extra.contains(&i) {
            out.extend_from_slice(l);
        }
    }
    Some(out)
}

/// The `*.qual` files that `tree`, git's merge of `ours` and `theirs`, holds with a record doubled:
/// path, mode and the blob without the extra copy. A file one side left alone is not looked at.
fn doubled(
    repo: &Path,
    tree: &str,
    ours: &str,
    theirs: &str,
) -> Result<Vec<(String, String, String)>> {
    let changed = |side: &str| -> Result<Vec<String>> {
        let args = ["diff-tree", "-r", "-z", "--name-only", "--no-renames"];
        Ok(nul(&git(repo, &[&args[..], &[side, tree]].concat())?))
    };
    let (mut o, t) = (changed(ours)?, changed(theirs)?);
    o.retain(|p| p.ends_with(".qual") && t.contains(p));
    let mut out = vec![];
    for path in o {
        let regular = |at: &str| {
            let m = mode_at(repo, at, &path)?;
            (m == "100644" || m == "100755").then_some(m)
        };
        let (Some(mode), Some(_), Some(_)) = (regular(tree), regular(ours), regular(theirs)) else {
            continue;
        };
        let at = |side: &str| blob(repo, &format!("{side}:{path}"));
        if let Some(text) = undouble(&at(ours)?, &at(theirs)?, &at(tree)?) {
            let b = write_blob(repo, &text)?;
            out.push((path, mode, b));
        }
    }
    Ok(out)
}

fn write_blob(repo: &Path, text: &[u8]) -> Result<String> {
    let o = run_env(repo, &["hash-object", "-w", "--stdin"], &[], Some(text))?;
    if !o.ok {
        bail!("git hash-object: {}", o.err.trim());
    }
    Ok(o.out.trim().to_string())
}

fn blob(repo: &Path, oid: &str) -> Result<Vec<u8>> {
    let o = run(repo, &["cat-file", "blob", oid])?;
    if !o.ok {
        bail!("git cat-file blob {oid}: {}", o.err.trim());
    }
    Ok(o.raw)
}

/// The `.qual` conflicts of `tree`, the merge of `ours` and `theirs`, settled, and the records it
/// doubled once again: the tree with those files whole, the conflicts that remain, and the paths
/// settled. Writes objects only.
pub(super) fn settle(
    repo: &Path,
    tree: String,
    sides: Vec<Side>,
    ours: &str,
    theirs: &str,
) -> Result<(String, Vec<Side>, Vec<String>)> {
    let mut left = vec![];
    // path, mode, blob; a conflicted file is the loop's below
    let mut fixes = doubled(repo, &tree, ours, theirs)?;
    fixes.retain(|f| !sides.iter().any(|s| s.path == f.0));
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
        let mode = mode.clone();
        fixes.push((s.path, mode, write_blob(repo, &text)?));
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
