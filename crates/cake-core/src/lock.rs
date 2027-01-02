//! `cake.lock`: what `cake ice` pins. A cake is iced when its plan resolves (every hunk in exactly
//! one slice or the fridge), the slices then the fridge rebuild wip's tree, and the lock on disk matches.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cut::Cut;
use crate::diff::Unit;
use crate::resolve::{Owned, resolve};
use crate::{diff, selector, tree};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub owner: String,
    pub tree: String,
    /// When this slice was first sliced (unix seconds), carried across re-slicing by [`stamp`].
    /// Never set for the fridge. Not part of whether a lock is stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baked: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub plan_sha256: String,
    /// Commit ids the refs resolved to when the cake was iced.
    pub base: String,
    pub wip: String,
    pub final_tree: String,
    pub steps: Vec<Step>,
    /// Each named selector's resolution, by name (none written when no slice `selects` one).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selectors: Vec<selector::Record>,
}

impl Lock {
    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("lock serializes")
    }
    pub fn parse(text: &str) -> Result<Lock> {
        Ok(toml::from_str(text)?)
    }
}

/// The cut's own invariant, counted: base..wip's changed lines (a unit with no lines, such as a
/// binary or a rename, is one), and how many each owner holds: each slice in plan order, then
/// the fridge. A cake that ices holds every line in exactly one owner, so the owners' counts add
/// up to `lines` and nothing is left over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub lines: usize,
    pub held: Vec<(String, usize)>,
}

impl Coverage {
    /// Count what `owned` holds of `us`, in `cut`'s plan order, then the fridge.
    pub fn of(us: &[Unit], owned: &Owned, cut: &Cut) -> Coverage {
        let atoms = |u: &Unit| diff::lines(u).len().max(1);
        let lines = us.iter().map(atoms).sum();
        let mut order: Vec<String> = cut.slices.iter().map(|s| s.id.clone()).collect();
        order.push("fridge".into());
        for o in owned.keys() {
            if !order.contains(o) {
                order.push(o.clone());
            }
        }
        let held = order
            .into_iter()
            .map(|o| {
                let n = owned.get(&o).map_or(0, |is| {
                    is.iter()
                        .map(|&i| match owned.split(i) {
                            Some(os) => os.iter().filter(|x| **x == o).count(),
                            None => atoms(&us[i]),
                        })
                        .sum()
                });
                (o, n)
            })
            .collect();
        Coverage { lines, held }
    }

    /// The lines the owners hold, all together.
    pub fn held_total(&self) -> usize {
        self.held.iter().map(|(_, n)| n).sum()
    }

    /// Lines no owner holds: 0 for a cake that ices.
    pub fn left_over(&self) -> usize {
        self.lines.saturating_sub(self.held_total())
    }

    /// Every line in exactly one owner: the owners' counts add up to the lines, no more, no less.
    pub fn exact(&self) -> bool {
        self.held_total() == self.lines
    }
}

/// Ice the cake: `Ok(lock)` when iced; `Err(reasons)` (the crumbs and problems) when not. The
/// slices' named selectors are resolved over the diff first, unless `cut` already carries them.
pub fn ice(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
) -> Result<Lock, Vec<String>> {
    ice_counted(repo, base, wip, plan_text, cut).map(|(lock, _)| lock)
}

/// [`ice`], with the cut's invariant counted from the same diff and resolution ([`Coverage`]).
/// `None` for a plan of commits: each slice is a whole commit, and its lines are not owned one by one.
pub fn ice_counted(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
) -> Result<(Lock, Option<Coverage>), Vec<String>> {
    let fail = |e: anyhow::Error| vec![e.to_string()];
    if cut.by_commit() {
        return ice_by_commit(repo, base, wip, plan_text, cut).map(|lock| (lock, None));
    }
    let us = tree::units(repo, base, wip).map_err(fail)?;
    let attached = selector::attached(cut, repo, base, wip, Some(&us), None)
        .map_err(|e| vec![format!("{e:#}")])?;
    let cut: &Cut = &attached;
    match resolve(&us, cut) {
        Err(p) => Err(p.iter().map(|x| x.to_string()).collect()),
        Ok(owned) => {
            // a slice that needs what only a later owner has does not build: not iced
            let why: Vec<String> = dependencies(repo, base, wip, cut, &us, &owned)
                .map_err(fail)?
                .iter()
                .map(|d| d.to_string())
                .collect();
            if !why.is_empty() {
                return Err(why);
            }
            let lock = ice_with(repo, base, wip, plan_text, cut, &us, &owned)?;
            Ok((lock, Some(Coverage::of(&us, &owned, cut))))
        }
    }
}

/// Ice a plan whose slices are commits: every slice names a commit, the commits are one line of
/// history from the base to the wip in plan order (each the first-parent descendant of the one
/// before, the first of the base), and the last one's tree is the wip's. Each step is its commit's
/// tree; there is no fridge to cut (an empty step closes the lock as for any cake). A commit
/// serves every hunk it makes, so `[fridge] never` and [`dependencies`] hold over each commit's
/// own hunks, as they do over a slice's.
fn ice_by_commit(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
) -> Result<Lock, Vec<String>> {
    let fail = |e: anyhow::Error| vec![format!("{e:#}")];
    let id = |r: &str| tree::rev(repo, r).map_err(fail);
    let mut why = vec![];
    let mut steps = vec![];
    // (slice, the commit below it, its commit)
    let mut spans: Vec<(String, String, String)> = vec![];
    let mut below = id(base)?;
    for s in &cut.slices {
        let Some(c) = &s.commit else {
            why.push(format!(
                "{}: a plan of commits needs a commit on every slice",
                s.id
            ));
            continue;
        };
        let c = match tree::rev(repo, c) {
            Ok(c) => c,
            Err(e) => {
                why.push(format!("{}: commit {c}: {e:#}", s.id));
                continue;
            }
        };
        if s.base.is_some() {
            why.push(format!(
                "{}: a slice of commits stands on the commit before it; no `base`",
                s.id
            ));
        }
        if !tree::is_ancestor(repo, &below, &c) || below == c {
            why.push(format!(
                "{}: {} does not come after {} in the wip's history",
                s.id,
                &c[..12],
                &below[..12]
            ));
        }
        let t = tree::tree_of(repo, &c).unwrap_or_default();
        steps.push(Step {
            owner: s.id.clone(),
            tree: t,
            baked: None,
        });
        spans.push((s.id.clone(), below, c.clone()));
        below = c;
    }
    let w = id(wip)?;
    if below != w && tree::tree_of(repo, &below) != tree::tree_of(repo, &w) {
        why.push(format!(
            "the last slice's commit {} is not the wip {}: every commit must be a slice",
            &below[..12.min(below.len())],
            &w[..12]
        ));
    }
    if why.is_empty() {
        why = commit_problems(repo, base, wip, cut, &spans).map_err(fail)?;
    }
    if !why.is_empty() {
        return Err(why);
    }
    let final_tree = tree::tree_of(repo, &w).unwrap_or_default();
    steps.push(Step {
        owner: "fridge".into(),
        tree: final_tree.clone(),
        baked: None,
    });
    Ok(Lock {
        plan_sha256: format!("{:x}", Sha256::digest(plan_text.as_bytes())),
        base: id(base)?,
        wip: w,
        final_tree,
        steps,
        selectors: vec![],
    })
}

/// For a plan of commits (`spans`: each slice, the commit below it, its commit): every hunk a
/// commit makes that `[fridge] never` names, and what a commit needs from a later one.
fn commit_problems(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    spans: &[(String, String, String)],
) -> anyhow::Result<Vec<String>> {
    let mut why = vec![];
    let mut us = vec![];
    let mut owner_of = vec![];
    let nevers = cut.never();
    for (slice, below, c) in spans {
        for u in tree::units(repo, below, c)? {
            // a rename out of a built-in class is that class's too, as `resolve` reads it
            if let Some((n, w)) = nevers.iter().find(|(n, w)| {
                crate::resolve::claims(n, &u)
                    || (w.is_some() && crate::resolve::renamed_out_of(n, &u))
            }) {
                why.push(
                    crate::resolve::Problem::NeverServed {
                        slice: slice.clone(),
                        path: u.path.clone(),
                        id: u.id.clone(),
                        never: n.to_string(),
                        why: *w,
                    }
                    .to_string(),
                );
            }
            us.push(u);
            owner_of.push(slice.clone());
        }
    }
    let names: Vec<String> = us.iter().map(|u| format!("{}#{}", u.path, u.id)).collect();
    for mut d in crate::deps::deps(repo, base, wip, &us, &owner_of, &names, &|u, h| {
        cut.sees(u, h)
    })? {
        // a commit's hunks do not move: its history does
        d.fix = format!(
            "bring {} into {} or a commit before it",
            d.has_hunk, d.needs
        );
        why.push(d.to_string());
    }
    Ok(why)
}

/// What each owner needs from a later one ([`crate::deps`]), for a resolved cake. A unit whose
/// lines are split among owners is read as its runs of added lines, each run one owner's and
/// named by its `path:+N-M` selector.
pub fn dependencies(
    repo: &Path,
    base: &str,
    wip: &str,
    cut: &Cut,
    us: &[crate::diff::Unit],
    owned: &tree::Owned,
) -> anyhow::Result<Vec<crate::deps::Dep>> {
    let mut whole = vec![String::from("fridge"); us.len()];
    for (o, ix) in owned.iter() {
        for &i in ix {
            whole[i] = o.clone();
        }
    }
    let (mut pieces, mut owner_of, mut names) = (vec![], vec![], vec![]);
    for (i, u) in us.iter().enumerate() {
        let Some(os) = owned.split(i) else {
            pieces.push(u.clone());
            owner_of.push(whole[i].clone());
            names.push(format!("{}#{}", u.path, u.id));
            continue;
        };
        let ls = crate::diff::lines(u);
        let mut j = 0;
        while j < ls.len() {
            if !ls[j].added {
                j += 1;
                continue;
            }
            let mut e = j;
            while e + 1 < ls.len() && ls[e + 1].added && os[e + 1] == os[j] {
                e += 1;
            }
            let added: Vec<String> = ls[j..=e].iter().map(|l| format!("+{}", l.text)).collect();
            pieces.push(crate::diff::Unit {
                body: format!(
                    "@@ -0,0 +{},{} @@\n{}",
                    ls[j].n,
                    e - j + 1,
                    added.join("\n")
                ),
                ..u.clone()
            });
            owner_of.push(os[j].clone());
            let run: Vec<usize> = (j..=e).collect();
            names.push(crate::resolve::line_selectors(u, &ls, &run).join(" "));
            j = e + 1;
        }
    }
    crate::deps::deps(repo, base, wip, &pieces, &owner_of, &names, &|u, h| {
        cut.sees(u, h)
    })
}

/// Two slices that do not stand on each other, and the files GitHub's merge of them conflicts on
/// (none when git calls it a conflict and names no file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Clash {
    pub slices: [String; 2],
    pub files: Vec<String>,
}

impl std::fmt::Display for Clash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b] = &self.slices;
        let files = match self.files.as_slice() {
            [] => "files git does not name".to_string(),
            fs => fs.join(", "),
        };
        write!(
            f,
            "warning: slices {a} and {b} do not stand on each other and GitHub cannot merge both: they conflict in {files}. Once one lands, the other's pull request conflicts (GitHub ignores merge drivers such as merge=union in .gitattributes). Stand one on the other, or keep their lines apart"
        )
    }
}

/// Every [`Clash`] of an iced cut, merged as GitHub merges ([`crate::stand::github_merge`]). Each
/// slice is one commit on the slice it stands on, so what two slices share below them is no
/// conflict. Two slices of which one stands on the other are not compared, and a file that already
/// conflicts one slice lower is named there alone. Writes objects only.
pub fn github_conflicts(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<Vec<Clash>> {
    let chains: Vec<Vec<usize>> = (0..cut.slices.len()).map(|i| cut.chain_of(i)).collect();
    // a slice stands only on earlier ones
    let apart: Vec<(usize, usize)> = (0..chains.len())
        .flat_map(|j| (0..j).map(move |i| (i, j)))
        .filter(|(i, j)| !chains[*j].contains(i))
        .collect();
    if apart.is_empty() {
        return Ok(vec![]);
    }
    let (us, owned) = tree::resolved(repo, base, wip, cut)?;
    let who = [
        ("GIT_AUTHOR_NAME", "cake"),
        ("GIT_AUTHOR_EMAIL", "cake@localhost"),
        ("GIT_AUTHOR_DATE", "@0 +0000"),
        ("GIT_COMMITTER_NAME", "cake"),
        ("GIT_COMMITTER_EMAIL", "cake@localhost"),
        ("GIT_COMMITTER_DATE", "@0 +0000"),
    ];
    let mut commits: Vec<String> = vec![];
    let parents = cut.parents();
    for (i, parent) in parents.iter().copied().enumerate() {
        let owners: Vec<&str> = chains[i].iter().map(|&j| cut.slices[j].id.as_str()).collect();
        let tree = tree::tree_of_owners(repo, base, &us, &owned, &owners)?;
        let on = match parent {
            Some(p) => commits[p].clone(),
            None => tree::rev(repo, base)?,
        };
        let args = ["commit-tree", "--no-gpg-sign", &tree, "-p", &on, "-m", &cut.slices[i].id];
        commits.push(tree::git(repo, &args, &who, None)?.trim().to_string());
    }
    let mut out = vec![];
    // every conflict found, inherited ones too; a slice's parent comes before it, so the pairs one
    // slice lower are in it by the time they are asked for
    let mut found: HashMap<(usize, usize), Vec<String>> = HashMap::new();
    for (i, j) in apart {
        let (_, all, clean) = crate::stand::github_merge_clean(repo, &commits[i], &commits[j])?;
        if clean {
            continue;
        }
        let lower: Vec<&Vec<String>> = [parents[i].map(|p| (p, j)), parents[j].map(|p| (i, p))]
            .into_iter()
            .flatten()
            .filter_map(|(a, b)| found.get(&(a.min(b), a.max(b))))
            .collect();
        let files: Vec<String> =
            all.iter().filter(|f| !lower.iter().any(|l| l.contains(*f))).cloned().collect();
        let inherited = if all.is_empty() {
            lower.iter().any(|l| l.is_empty())
        } else {
            files.is_empty()
        };
        if !inherited {
            let slices = [i, j].map(|k| cut.slices[k].id.clone());
            out.push(Clash { slices, files });
        }
        found.insert((i, j), all);
    }
    Ok(out)
}

/// `ice` for a caller that already resolved (so a verb diffs and resolves once).
pub fn ice_with(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    cut: &Cut,
    us: &[crate::diff::Unit],
    owned: &tree::Owned,
) -> Result<Lock, Vec<String>> {
    let fail = |e: anyhow::Error| vec![e.to_string()];
    let out = tempfile::tempdir().map_err(|e| fail(e.into()))?;
    let made = tree::slice_with(repo, base, cut, out.path(), us, owned).map_err(fail)?;
    tree::tree_check_with(repo, base, wip, cut, us, owned).map_err(fail)?;
    let id = |r: &str| tree::rev(repo, r).map_err(fail);
    let final_tree = made.last().map(|(_, t)| t.clone()).unwrap_or_default();
    Ok(Lock {
        plan_sha256: format!("{:x}", Sha256::digest(plan_text.as_bytes())),
        base: id(base)?,
        wip: id(wip)?,
        final_tree,
        steps: made
            .into_iter()
            .map(|(owner, tree)| Step {
                owner,
                tree,
                baked: None,
            })
            .collect(),
        selectors: cut
            .selections
            .values()
            .map(|s| s.resolution.clone())
            .collect(),
    })
}

/// The wip a lock was iced on, when `wip` is only that wip plus commits that touch nothing but
/// `[fridge] never` paths (the lock and plan a wip keeps in its own tree): `Some(recorded wip)`.
/// A lock cannot name the commit that holds it, so `ice --check` on the tip re-ices the recorded
/// wip instead. `None` (check `wip` itself, as ever) when `wip` is the recorded wip, the recorded
/// wip is not an ancestor of it, or any commit between them touches a path `never` does not name.
pub fn iced_below(repo: &Path, cut: &Cut, on_disk: &Lock, wip: &str) -> Option<String> {
    let tip = tree::rev(repo, wip).ok()?;
    let rec = tree::rev(repo, &on_disk.wip).ok()?;
    if tip == rec || !tree::is_ancestor(repo, &rec, &tip) {
        return None;
    }
    let range = format!("{rec}..{tip}");
    let commits = tree::git(repo, &["rev-list", &range], &[], None).ok()?;
    for c in commits.lines().filter(|l| !l.is_empty()) {
        let parent = tree::rev(repo, &format!("{c}^1")).ok()?;
        for u in tree::units(repo, &parent, c).ok()? {
            if !cut
                .fridge
                .never
                .iter()
                .any(|n| crate::resolve::claims(n, &u))
            {
                return None;
            }
        }
    }
    Some(rec)
}

/// Why `on_disk` no longer matches a fresh `now`; empty = still iced.
pub fn stale(on_disk: &Lock, now: &Lock) -> Vec<String> {
    let mut why = Vec::new();
    if on_disk.plan_sha256 != now.plan_sha256 {
        why.push("the plan changed since the lock was written".to_string());
    }
    if on_disk.base != now.base {
        why.push(format!("base moved: {} -> {}", on_disk.base, now.base));
    }
    if on_disk.wip != now.wip {
        why.push(format!("wip moved: {} -> {}", on_disk.wip, now.wip));
    }
    let trees = |l: &Lock| -> Vec<(String, String)> {
        l.steps
            .iter()
            .map(|s| (s.owner.clone(), s.tree.clone()))
            .collect()
    };
    if trees(on_disk) != trees(now) {
        why.push("the step trees differ".to_string());
    }
    // each named selector's resolution: its file, versions, inputs, spans and selected lines
    let names: std::collections::BTreeSet<&str> = on_disk
        .selectors
        .iter()
        .chain(&now.selectors)
        .map(|r| r.name.as_str())
        .collect();
    for n in names {
        let of = |l: &'_ Lock| l.selectors.iter().find(|r| r.name == n).cloned();
        let (a, b) = (of(on_disk), of(now));
        // a lock written before records kept their `selected` lines is compared without them
        let b = match (&a, b) {
            (Some(a), Some(b)) if a.selected.is_none() => Some(selector::Record {
                selected: None,
                ..b
            }),
            (_, b) => b,
        };
        match (a, b) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => {
                let mut what = vec![];
                if a.file_sha256 != b.file_sha256 {
                    what.push("its file".to_string());
                }
                if a.versions != b.versions {
                    what.push("the engine versions".to_string());
                }
                if a.spans != b.spans {
                    what.push(format!(
                        "spans [{}] -> [{}]",
                        a.spans.join(" "),
                        b.spans.join(" ")
                    ));
                }
                if a.lines != b.lines || a.selected_sha256 != b.selected_sha256 {
                    what.push(format!("selected lines {} -> {}", a.lines, b.lines));
                }
                if what.is_empty() {
                    what.push("its inputs".to_string());
                }
                why.push(format!("selector {n}: {} changed", what.join(", ")));
            }
            (None, _) => why.push(format!("selector {n}: not in the lock")),
            (_, None) => why.push(format!(
                "selector {n}: in the lock, but no slice selects it"
            )),
        }
    }
    why
}

/// Give every slice of `lock` its `baked` time: the one `prev` had for the same slice id (so a
/// slice keeps its age through re-slicing), else `now`. The fridge is never stamped: its clock does
/// not run.
pub fn stamp(lock: &mut Lock, prev: Option<&Lock>, now: u64) {
    for s in &mut lock.steps {
        if s.owner == "fridge" {
            s.baked = None;
            continue;
        }
        s.baked = prev
            .and_then(|p| p.steps.iter().find(|x| x.owner == s.owner))
            .and_then(|x| x.baked)
            .or(Some(now));
    }
}
