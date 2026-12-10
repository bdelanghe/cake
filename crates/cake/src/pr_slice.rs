//! `cake pr-slice`: is a pull request exactly one planned slice, and is its intent recorded?
//!
//! The plan and the records are read from the pinned wip commit, never from the pull request: its
//! branch carries neither, and a copy it brought is not looked at. From the pull request come only
//! its head commit and the base it is against.
//!
//! What is proven: the diff has every hunk the plan gives the slice and no other; no name or field it
//! needs comes from a later slice (`cake deps`, read lexically); an intent record names the slice; no
//! record naming it is about a file it does not change. What is not: that the intent describes the
//! change. That stays a person's judgment.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use cake_core::{bake, cut::Cut, lock, qual, resolve::resolve, tree};

pub struct Ask<'a> {
    pub repo: &'a Path,
    /// the full commit id the plan and the records are read from
    pub wip: &'a str,
    /// the plan's path in that commit
    pub plan: &'a str,
    /// the plan's base, when it is not the one the plan names (a CI checkout has `origin/main` only)
    pub base: &'a str,
    /// the pull request's base and head
    pub pr_base: &'a str,
    pub head: &'a str,
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let o = std::process::Command::new("git").arg("-C").arg(repo).args(args).output()?;
    if !o.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim_end().to_string())
}

/// The slice the head commit says it is (`Cake-Slice`). It only picks which planned slice the diff
/// is compared with, so naming another one fails the comparison.
fn named(repo: &Path, head: &str) -> Result<String> {
    let of = "--format=%(trailers:key=Cake-Slice,valueonly,separator=%x00)";
    let t = git(repo, &["log", "-1", of, head])?;
    let mut all = t.split('\0').map(str::trim).filter(|s| !s.is_empty());
    match (all.next(), all.next()) {
        (Some(one), None) => Ok(one.to_string()),
        (None, _) => bail!("not a slice: its head commit has no Cake-Slice trailer, so cake did not cut it"),
        _ => bail!("not a slice: its head commit names more than one slice"),
    }
}

/// The `cake/slice` proof for a served slice: every commit from `base` to `head` names `slice` in
/// one `Cake-Slice` trailer and carries a signature git verifies (`%G?` is `G`). `None`: it holds;
/// `Some(why)`: the first commit that breaks it, and how. No commit in the range is a failure too.
/// Slice commits are baked unsigned (docs/signing.md), so today this fails until signing changes.
pub fn proof(repo: &Path, base: &str, head: &str, slice: &str) -> Result<Option<String>> {
    let range = format!("{base}..{head}");
    let of = "--format=%H%x00%G?%x00%(trailers:key=Cake-Slice,valueonly,separator=%x01)%x1e";
    let log = git(repo, &["log", of, &range])?;
    Ok(judge(&log, slice))
}

/// The commit `rev` names, if it names one.
pub fn sha_of(repo: &Path, rev: &str) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")]).ok()
}

/// [`proof`] on `git log`'s output: records split by `\x1e`, fields by `\0`, trailer values by `\x01`.
fn judge(log: &str, slice: &str) -> Option<String> {
    let commits: Vec<&str> = log.split('\x1e').map(str::trim).filter(|c| !c.is_empty()).collect();
    if commits.is_empty() {
        return Some("no commits between the base and the head".into());
    }
    for c in commits {
        let mut f = c.split('\0');
        let (sha, sig, trailers) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
        let short = &sha[..sha.len().min(12)];
        let named: Vec<&str> = trailers.split('\x01').map(str::trim).filter(|s| !s.is_empty()).collect();
        match named.as_slice() {
            [] => return Some(format!("{short}: no Cake-Slice trailer")),
            [one] if *one == slice => {}
            [one] => return Some(format!("{short}: Cake-Slice is `{one}`, not `{slice}`")),
            _ => return Some(format!("{short}: more than one Cake-Slice trailer")),
        }
        if sig != "G" {
            return Some(format!("{short}: signature not verified ({})", if sig.is_empty() { "?" } else { sig }));
        }
    }
    None
}

fn hunks(repo: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    Ok(tree::units(repo, base, head)?
        .iter()
        .map(|u| format!("{}#{}", u.path, u.id))
        .collect())
}

/// The slice and every reason the pull request is not exactly it (none: it is).
pub fn check(a: &Ask) -> Result<(String, Vec<String>)> {
    if a.wip.len() != 40 || !a.wip.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--wip is a full commit id: the plan and the records are read from a pinned commit");
    }
    let slice = named(a.repo, a.head)?;
    let text = git(a.repo, &["show", &format!("{}:{}", a.wip, a.plan)])? + "\n";
    let cut = Cut::parse(&text)?;
    if !cut.slices.iter().any(|s| s.id == slice) {
        return Ok((slice.clone(), vec![format!("not a slice: the plan has no slice `{slice}`")]));
    }
    let base = match a.base {
        "" => cut.meta.base.as_deref().unwrap_or("main"),
        b => b,
    };
    // the commit of the base that the pull request was cut on: what the base gained since is no slice's.
    // It is always a commit of the base, so a head can only pick an older one, where the plan must still hold.
    let base = git(a.repo, &["merge-base", base, a.head])?;
    let base = base.as_str();
    let units = tree::units(a.repo, base, a.wip)?;
    let owned = match resolve(&units, &cut) {
        Ok(o) => o,
        Err(p) => return Ok((slice, p.iter().map(|x| format!("the plan does not resolve: {x}")).collect())),
    };
    let mut why: Vec<String> = lock::dependencies(a.repo, base, a.wip, &cut, &units, &owned)?
        .iter()
        .filter(|d| d.needs == slice)
        .map(|d| format!("needs a later slice: {d}"))
        .collect();
    let iced = lock::ice_with(a.repo, base, a.wip, &text, &cut, &units, &owned).map_err(|e| anyhow!(e.join("; ")))?;
    let baked = bake::bake(a.repo, base, a.wip, &cut, &iced, |id| cake_gh::head_of(&cut, id), None, Some(&slice))?;
    let mine = baked
        .iter()
        .find(|b| b.slice == slice)
        .ok_or_else(|| anyhow!("{slice}: bake made no commit"))?;
    let planned = hunks(a.repo, &mine.parent, &mine.commit)?;
    let from = git(a.repo, &["merge-base", a.pr_base, a.head])?;
    let has = hunks(a.repo, &from, a.head)?;
    why.extend(has.iter().filter(|h| !planned.contains(h)).map(|h| format!("extra hunk: {h} is not in slice `{slice}`")));
    why.extend(planned.iter().filter(|h| !has.contains(h)).map(|h| format!("missing hunk: {h} of slice `{slice}`")));
    why.extend(records(&slice, &planned, &qual::read(a.repo, a.wip)?));
    Ok((slice, why))
}

/// What is wrong with the records of `slice`, which changes the files of `planned`.
fn records(slice: &str, planned: &[String], all: &[qual::Record]) -> Vec<String> {
    let tag = format!("slice:{slice}");
    let files: Vec<&str> = planned.iter().filter_map(|h| h.rsplit_once('#').map(|(f, _)| f)).collect();
    let (here, elsewhere): (Vec<&qual::Record>, Vec<_>) = all
        .iter()
        .filter(|r| r.tags.contains(&tag))
        .partition(|r| r.file.is_empty() || files.contains(&r.file.as_str()));
    let mut why = vec![];
    if !here.iter().any(|r| r.kind == "intent") {
        why.push(format!("no record: no intent record tagged `{tag}` on a file the slice changes"));
    }
    why.extend(elsewhere.iter().map(|r| {
        format!("wrong record: the {} record \"{}\" names `{slice}` and is about {}, which it does not change", r.kind, r.summary, r.file)
    }));
    why
}

#[cfg(test)]
mod proof_tests {
    use super::judge;

    fn rec(sha: &str, sig: &str, trailers: &[&str]) -> String {
        format!("{sha}\0{sig}\0{}\x1e\n", trailers.join("\x01"))
    }

    #[test]
    fn every_commit_signed_and_named_holds() {
        let log = rec("a".repeat(40).as_str(), "G", &["s1"]) + &rec(&"b".repeat(40), "G", &["s1"]);
        assert_eq!(judge(&log, "s1"), None);
    }

    #[test]
    fn an_unsigned_commit_fails_naming_it() {
        let log = rec(&"a".repeat(40), "N", &["s1"]);
        assert_eq!(judge(&log, "s1").unwrap(), "aaaaaaaaaaaa: signature not verified (N)");
    }

    #[test]
    fn a_missing_or_other_slice_fails() {
        assert_eq!(judge(&rec(&"c".repeat(40), "G", &[]), "s1").unwrap(), "cccccccccccc: no Cake-Slice trailer");
        assert_eq!(
            judge(&rec(&"c".repeat(40), "G", &["s2"]), "s1").unwrap(),
            "cccccccccccc: Cake-Slice is `s2`, not `s1`"
        );
        assert!(judge(&rec(&"c".repeat(40), "G", &["s1", "s2"]), "s1").unwrap().contains("more than one"));
    }

    #[test]
    fn no_commits_fails() {
        assert!(judge("", "s1").is_some());
    }
}
