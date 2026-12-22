//! `cake bake`: the slice branches, generated from the one wip commit. `bake` never rewrites the wip (only `cake stand --apply` does).
//!
//! Each slice becomes one commit whose tree is the base plus its chain's hunks (the slices it stands
//! on, then its own), on the commit of the slice it stands on, or on the base when it stands on the
//! trunk. For a plan that is one chain that is the slice tree `cake ice` proves, so the top slice
//! plus the fridge is the wip's tree. The message is the slice's intent record: its summary, then its detail. Author and committer are the wip commit's, the
//! dates are the base commit's: the same wip and plan give the same commits, and a wip commit that
//! leaves a slice alone leaves its commit alone. A branch moves only when its slice, or a slice
//! below it, or the base changed.

use std::path::Path;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::cut::Cut;
use crate::lock::Lock;
use crate::tree::{git, rev};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Baked {
    pub slice: String,
    pub branch: String,
    pub commit: String,
    pub parent: String,
    pub tree: String,
    /// where `branch` points now (`None`: no such branch)
    pub was: Option<String>,
    /// workspace members taken out because their crate is not in this slice
    pub dropped: Vec<String>,
}

impl Baked {
    /// `new`, `same` or `moves`
    pub fn state(&self) -> &'static str {
        match &self.was {
            None => "new",
            Some(w) if *w == self.commit => "same",
            Some(_) => "moves",
        }
    }
}

/// The message of a slice's commit: its title, then its prose, then the `Cake-Slice` trailer
/// that names the slice (stable however its PR title or branch is named).
pub fn message(title: &str, prose: Option<&str>, slice: &str) -> String {
    match prose.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{title}\n\n{p}\n\nCake-Slice: {slice}\n"),
        None => format!("{title}\n\nCake-Slice: {slice}\n"),
    }
}

/// A slice commit's message, derived from its intent records ([`crate::qual::for_slice`] over the
/// files `parent..tree` changes): the first intent's summary, then its detail. A slice with no
/// intent record has no derived text, so its subject is its id: it is held, never served. With a
/// `house` ([`crate::words`]) it is the checked words the pull request has, or the id when held.
fn derived_message(
    repo: &Path,
    parent: &str,
    tree: &str,
    slice: &str,
    records: &[crate::qual::Record],
    house: Option<&crate::words::House>,
) -> Result<String> {
    // with a house, the files as `derive::facts` lists them: both sides of a rename
    let mut diff = vec!["diff", "--name-only", parent, tree];
    if house.is_some() {
        diff.insert(1, "--no-renames");
    }
    let files: Vec<String> = git(repo, &diff, &[], None)?
        .lines()
        .map(str::to_string)
        .collect();
    if let Some(h) = house {
        return Ok(match h.pinned(repo, slice, &files, records) {
            Ok((t, _)) => message(&t.title, Some(&t.commit()), slice),
            Err(_) => message(slice, None, slice),
        });
    }
    let (intents, _) = crate::qual::for_slice(slice, &files, records);
    crate::qual::verify_pins(repo, &crate::qual::pins(&intents[..intents.len().min(1)]))?;
    Ok(match intents.first() {
        Some(r) => message(&r.summary, Some(&r.detail), slice),
        None => message(slice, None, slice),
    })
}

/// [`bake_report`], then a hard error naming every slice whose tree does not build.
#[allow(clippy::too_many_arguments)]
pub fn bake(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    lock: &Lock,
    branch_of: impl Fn(&str) -> String,
    gate: Option<&str>,
    only: Option<&str>,
) -> Result<Vec<Baked>> {
    let (out, broken) = bake_report(repo, base, wip, cut, lock, branch_of, gate, only)?;
    if !broken.is_empty() {
        bail!(
            "{} of {} slice(s) do not build:\n{}",
            broken.len(),
            cut.slices.len(),
            broken.join("\n")
        );
    }
    Ok(out)
}

/// Make (in the object store only) each slice's commit; `branch_of` names its branch. Unlike
/// [`bake`], a slice whose tree does not build is reported, not a hard error: `cake fix` needs
/// every other slice's commit (and tree) even when one is broken, to look for the move that fixes
/// it.
#[allow(clippy::too_many_arguments)]
pub fn bake_report(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    lock: &Lock,
    branch_of: impl Fn(&str) -> String,
    gate: Option<&str>,
    only: Option<&str>,
) -> Result<(Vec<Baked>, Vec<String>)> {
    if let Some(o) = only
        && !cut.slices.iter().any(|s| s.id == o)
    {
        bail!("--only {o}: not a slice of the plan");
    }
    // who: the wip commit's author and committer. when: the base commit's date, so a wip commit
    // that leaves a slice alone gives the same commit. Baking is a function of base, wip and plan
    let log = |format: &str, c: &str| git(repo, &["log", "-1", format, "--date=raw", c], &[], None);
    let who = log("--format=%an%x00%ae%x00%cn%x00%ce", wip)?;
    let f: Vec<&str> = who.trim_end().split('\0').collect();
    if f.len() != 4 {
        bail!("cannot read the author and committer of {wip}");
    }
    let base_commit = rev(repo, base)?;
    let when = log("--format=%cd", &base_commit)?;
    let when = when.trim();
    let env = [
        ("GIT_AUTHOR_NAME", f[0]),
        ("GIT_AUTHOR_EMAIL", f[1]),
        ("GIT_AUTHOR_DATE", when),
        ("GIT_COMMITTER_NAME", f[2]),
        ("GIT_COMMITTER_EMAIL", f[3]),
        ("GIT_COMMITTER_DATE", when),
    ];
    let parents = cut.parents();
    // the commit messages are the slices' intent records, read from the wip as `serve pr` does
    let records = crate::qual::read(repo, wip)?;
    let house = crate::words::House::read(repo, base, wip)?;
    let mut out: Vec<Baked> = vec![];
    // a slice's own tree: the base plus its chain's hunks (one chain: ice's cumulative step tree);
    // a slice that is a commit: that commit's tree (the lock's step)
    let (us, owned) = if cut.by_commit() {
        (vec![], Default::default())
    } else {
        crate::tree::resolved(repo, base, wip, cut)?
    };
    // --only: the slice and the slices it stands on are baked, nothing else
    let wanted: Vec<usize> = match only {
        Some(o) => cut.chain_of(cut.slices.iter().position(|s| s.id == o).unwrap()),
        None => (0..cut.slices.len()).collect(),
    };
    // every slice is checked; the ones that do not build are reported together
    let mut broken: Vec<String> = vec![];
    // each baked slice's own tree, by id, for the slice above it
    let mut owns: std::collections::HashMap<String, String> = Default::default();
    for (i, s) in cut.slices.iter().enumerate() {
        if !wanted.contains(&i) {
            continue;
        }
        let chain: Vec<&str> = cut
            .chain_of(i)
            .iter()
            .map(|&j| cut.slices[j].id.as_str())
            .collect();
        let own = if cut.by_commit() {
            lock.steps
                .iter()
                .find(|x| x.owner == s.id)
                .map(|x| x.tree.clone())
                .ok_or_else(|| anyhow::anyhow!("{}: no step in the lock (re-ice)", s.id))?
        } else {
            crate::tree::tree_of_owners(repo, base, &us, &owned, &chain)?
        };
        if !cut.by_commit()
            && chain.len() == i + 1
            && let Some(step) = lock.steps.iter().find(|x| x.owner == s.id)
            && step.tree != own
        {
            bail!(
                "{}: its chain's tree is not the lock's step tree (re-ice)",
                s.id
            );
        }
        let parent = match parents[i] {
            Some(p) => out
                .iter()
                .find(|b| b.slice == cut.slices[p].id)
                .map(|b| b.commit.clone())
                .ok_or_else(|| anyhow::anyhow!("{}: its parent was not baked", s.id))?,
            None => base_commit.clone(),
        };
        // what the slice changes from the slice below it (its own tree, before any derivation),
        // or from the base: what the gate's scoped checks read
        let below = match parents[i] {
            Some(p) => owns
                .get(&cut.slices[p].id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("{}: its parent was not baked", s.id))?,
            None => base_commit.clone(),
        };
        let scoped = match gate {
            Some(_) => Some(crate::cargo::Scoped {
                slice: s.id.clone(),
                changes: crate::gate::Changes::between(repo, &below, &own)?,
            }),
            None => None,
        };
        owns.insert(s.id.clone(), own.clone());
        // a Cargo workspace is derived for the slice and must load (and pass the gate, if given)
        let (tree, dropped) =
            match crate::cargo::derive_scoped(repo, &own, wip, gate, scoped.as_ref()) {
            Ok(Some(d)) => (d.tree, d.dropped),
            Ok(None) => (own.clone(), vec![]),
            Err(e) => {
                broken.push(format!("{}: its tree does not build: {e:#}", s.id));
                (own.clone(), vec![])
            }
        };
        let markers = crate::tree::conflict_markers(repo, &base_commit, &tree)?;
        if !markers.is_empty() {
            broken.push(format!(
                "{}: its tree adds conflict markers: {}",
                s.id,
                markers.join("; ")
            ));
        }
        let msg = derived_message(repo, &parent, &tree, &s.id, &records, house.as_ref())?;
        let commit = git(
            repo,
            &[
                "commit-tree",
                "--no-gpg-sign",
                &tree,
                "-p",
                &parent,
                "-F",
                "-",
            ],
            &env,
            Some(&msg),
        )?
        .trim()
        .to_string();
        let branch = branch_of(&s.id);
        let was = git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{branch}"),
            ],
            &[],
            None,
        )
        .ok()
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty());
        out.push(Baked {
            slice: s.id.clone(),
            branch,
            commit,
            parent,
            tree,
            dropped,
            was,
        });
    }
    Ok((out, broken))
}

/// Point each branch at its baked commit (local refs only; nothing is pushed).
pub fn apply(repo: &Path, baked: &[Baked]) -> Result<()> {
    for b in baked.iter().filter(|b| b.state() != "same") {
        git(
            repo,
            &["update-ref", &format!("refs/heads/{}", b.branch), &b.commit],
            &[],
            None,
        )?;
    }
    Ok(())
}
