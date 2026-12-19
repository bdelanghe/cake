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
    let o = cake_core::pinned_tools::account_git()?.arg("-C").arg(repo).args(args).output()?;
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
    let cut = Cut::load(&text)?;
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
