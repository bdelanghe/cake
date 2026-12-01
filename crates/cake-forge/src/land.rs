//! `cake land`: a bors-style queue over a stack. From the bottom of each of the plan's chains, the
//! longest run of slices that are ready to land: each has an open change request, is pinned
//! (`cake pin`: done planning), is not a draft, and its head commit's checks are all green. The
//! bottom one must be on the trunk. Then the run lands one change request at a time from the
//! bottom (a stacked merge on the top one can fail a signature rule, and a rules bypass is allowed
//! only on the bottom-most one); `cake land --apply` repeats. The merge carries the head commit as
//! checked, so a push after the check makes the forge refuse instead of landing unchecked code.

use serde::Serialize;

use crate::want::Wants;
use crate::ChangeRequest;

/// One check run, as the audit records it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckRun {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub url: String,
}

fn green(conclusion: &str) -> bool {
    matches!(conclusion, "success" | "neutral" | "skipped")
}

/// The checks of one commit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Checks {
    Green,
    /// every run is green except the one check accepted as failed (by name, exactly), which failed
    Accepted(String),
    /// some are still running or queued
    Pending,
    /// names of the runs that failed (or were cancelled, timed out, need action)
    Failed(Vec<String>),
    /// no check ran on it: nothing proved it
    None,
}

impl Checks {
    /// The verdict on `runs` (the latest run of each check name; a run is `completed` or not, and
    /// completed ones conclude `success`, `neutral`, `skipped` or something failing). A failure of
    /// exactly the check `accept` (and nothing else failing or still running) is
    /// [`Checks::Accepted`].
    pub fn from_runs(runs: &[CheckRun], accept: Option<&str>) -> Checks {
        let c = Checks::verdict(runs);
        let Some(a) = accept else { return c };
        let others_green = runs
            .iter()
            .filter(|r| r.name != a)
            .all(|r| r.status == "completed" && green(&r.conclusion));
        let it_failed = runs
            .iter()
            .any(|r| r.name == a && r.status == "completed" && !green(&r.conclusion));
        let only_it_failed =
            matches!(&c, Checks::Failed(f) if f.iter().all(|x| x.starts_with(&format!("{a} ("))));
        if others_green && it_failed {
            Checks::Accepted(a.to_string())
        } else if only_it_failed {
            // the accepted failure, and the others still running
            Checks::Pending
        } else {
            c
        }
    }

    fn verdict(runs: &[CheckRun]) -> Checks {
        if runs.is_empty() {
            return Checks::None;
        }
        let mut failed = vec![];
        let mut pending = false;
        for r in runs {
            if r.status != "completed" {
                pending = true;
                continue;
            }
            if !green(&r.conclusion) {
                failed.push(format!("{} ({})", r.name, r.conclusion));
            }
        }
        if !failed.is_empty() {
            Checks::Failed(failed)
        } else if pending {
            Checks::Pending
        } else {
            Checks::Green
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    pub slice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// ready to land, or why not (the queue stops at the first that is not)
    pub ready: bool,
    pub why: String,
}

/// The one merge that lands the next change request: squashed, onto its base, as checked.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Merge {
    pub number: u64,
    /// the head commit the checks were read at; the forge refuses if it moved
    pub head_sha: String,
    /// merge past the forge's rules (an accepted failed check, or a standing ruling)
    pub bypass_rules: bool,
    pub commit_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Landing {
    /// from the bottom; the run is the leading `ready` steps
    pub steps: Vec<Step>,
    /// the one merge that lands the run, if any is ready
    pub merge: Option<Merge>,
}

/// The landing for `wants`' chains. `pinned(slice)` says whether the slice is pinned; `checks(sha)`
/// gives a head commit's checks; `trunk` is the branch a bottom change request must be on.
pub fn plan_land(
    wants: &Wants,
    open: &[ChangeRequest],
    trunk: &str,
    pinned: &dyn Fn(&str) -> bool,
    checks: &mut dyn FnMut(&str) -> anyhow::Result<Checks>,
) -> anyhow::Result<Landing> {
    plan_land_after(wants, open, trunk, pinned, checks, &[])
}

/// [`plan_land`], with the bottom of the chain already landed by this run (`landed`: their slices,
/// merged one at a time): the queue starts above them.
pub fn plan_land_after(
    wants: &Wants,
    open: &[ChangeRequest],
    trunk: &str,
    pinned: &dyn Fn(&str) -> bool,
    checks: &mut dyn FnMut(&str) -> anyhow::Result<Checks>,
    landed: &[String],
) -> anyhow::Result<Landing> {
    // every chain is its own queue; the first chain with a ready run gives this run's merge
    // (`cake land --apply` repeats until none is ready)
    let mut all = Landing {
        steps: vec![],
        merge: None,
    };
    for c in &wants.chains {
        let l = land_chain(wants, c, open, trunk, pinned, checks, landed)?;
        all.steps.extend(l.steps);
        if all.merge.is_none() {
            all.merge = l.merge;
        }
    }
    Ok(all)
}

fn land_chain(
    wants: &Wants,
    chain: &[usize],
    open: &[ChangeRequest],
    trunk: &str,
    pinned: &dyn Fn(&str) -> bool,
    checks: &mut dyn FnMut(&str) -> anyhow::Result<Checks>,
    landed: &[String],
) -> anyhow::Result<Landing> {
    let mut steps = vec![];
    let mut top: Option<&ChangeRequest> = None;
    let mut stopped = false;
    let mut accepted: Vec<(String, String)> = vec![];
    let chain: Vec<usize> = chain
        .iter()
        .copied()
        .skip_while(|&i| landed.contains(&wants.list[i].slice))
        .collect();
    let chain = &chain;
    for (k, &i) in chain.iter().enumerate() {
        let w = &wants.list[i];
        let pr = open.iter().find(|p| p.head == w.head && p.state == "open");
        let why = if stopped {
            Some("waits for the slice below it".to_string())
        } else {
            match pr {
                None => Some("no open PR".to_string()),
                Some(p) if k == 0 && p.base != trunk => {
                    Some(format!("its PR is on {}, not {trunk}", p.base))
                }
                Some(_) if !pinned(&w.slice) => Some("not pinned (still planning)".to_string()),
                Some(p) if p.draft => Some("its PR is a draft".to_string()),
                Some(p) => match checks(&p.head_sha)? {
                    Checks::Green => None,
                    Checks::Accepted(a) => {
                        accepted.push((w.slice.clone(), a));
                        None
                    }
                    Checks::Pending => Some("checks are still running".to_string()),
                    Checks::None => Some("no checks ran on its head".to_string()),
                    Checks::Failed(f) => Some(format!("checks failed: {}", f.join(", "))),
                },
            }
        };
        let ready = why.is_none();
        if ready {
            top = pr;
        } else {
            stopped = true;
        }
        steps.push(Step {
            slice: w.slice.clone(),
            pr: pr.map(|p| p.number),
            ready,
            why: why.unwrap_or_else(|| match accepted.last() {
                Some((sl, a)) if *sl == w.slice => {
                    format!("ready: pinned, ready for review; every check green but {a}, which failed and is accepted")
                }
                _ => "ready: pinned, ready for review, checks green".into(),
            }),
        });
    }
    // every run lands one change request at a time from the bottom, each a signed squash: a
    // rules bypass (an accepted failed check) is allowed only on the bottom-most unmerged one, and
    // a stacked merge on the top one can fail a branch's signature rule
    let target = top.and(chain.first().and_then(|&i| {
        open.iter()
            .find(|p| p.head == wants.list[i].head && p.state == "open")
    }));
    let merge = target.map(|p| Merge {
        number: p.number,
        head_sha: p.head_sha.clone(),
        bypass_rules: !accepted.is_empty(),
        commit_message: None,
    });
    Ok(Landing { steps, merge })
}

/// One check of a change request's head commit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckStatus {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    /// the branch's rules require this check
    pub required: bool,
}

/// One slice and what the forge says of its change request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SliceStatus {
    pub slice: String,
    pub branch: String,
    /// `None`: no open change request for the branch
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// `open`, or `none` when the slice has no open change request
    pub state: String,
    pub draft: bool,
    /// `None` while the forge is still computing
    pub mergeable: Option<bool>,
    /// the forge's word for why it can or cannot merge (clean, blocked, behind, dirty, …)
    pub merge_state: String,
    /// every check of the head commit (the latest run of each name), then the required ones that
    /// have not run at all (status `missing`)
    pub checks: Vec<CheckStatus>,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED (reviewers requested, none decided) or NONE
    pub review_decision: String,
}

/// The text form: one line per slice, its checks under it.
pub fn render(rows: &[SliceStatus]) -> String {
    let mut s = String::new();
    for r in rows {
        match r.pr {
            None => s.push_str(&format!("{}: no open PR ({})\n", r.slice, r.branch)),
            Some(n) => {
                let mergeable = match r.mergeable {
                    Some(true) => "mergeable",
                    Some(false) => "conflicting",
                    None => "mergeable unknown",
                };
                s.push_str(&format!(
                    "{}: #{n} {}{} {mergeable} ({}) review {}\n",
                    r.slice,
                    r.state,
                    if r.draft { " draft" } else { "" },
                    r.merge_state,
                    r.review_decision
                ));
                for c in &r.checks {
                    let outcome = if c.conclusion.is_empty() {
                        c.status.clone()
                    } else {
                        c.conclusion.clone()
                    };
                    s.push_str(&format!(
                        "    {}{}: {outcome}\n",
                        c.name,
                        if c.required { " (required)" } else { "" }
                    ));
                }
            }
        }
    }
    s
}
