//! `cake land`: a bors-style queue over a stack. From the bottom of each of the plan's chains, the
//! longest run of slices that are ready to land: each has an open PR, is pinned (`cake pin`: done
//! planning), is not a draft, and its head commit's checks are all green. The bottom one's PR
//! must be on the trunk. Then the run lands one PR at a time from the bottom, each with one
//! `PUT …/pulls/{n}/merge-async` (a stacked merge on the top PR can fail a required_signatures
//! rule, and a bypass is allowed only on the bottom-most PR); `cake land --apply` repeats. Formerly
//! ONE request landed the whole run: `PUT …/pulls/{top}/merge-async`
//! with `merge_method = squash` (GitHub signs a squash; docs/signing.md) and `sha` = the top PR's
//! head as checked, so a push after the check makes GitHub refuse instead of landing unchecked
//! code. For a stacked PR GitHub merges the open PRs below it too.

use serde::Serialize;
use serde_json::{Value, json};

use crate::{Pr, Request, Wants, generated};

/// One check run, as the audit records it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Run {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub url: String,
}

/// Every check run a `…/commits/{sha}/check-runs[?…]` path lists, every page, as one check-runs
/// list (`total_count`, `check_runs`). One GET reads only the first page (30), so a failure past it
/// would read as green; a read shorter than GitHub's `total_count` is an error (fails closed).
pub fn check_runs(get: crate::read::Get, path: &str) -> anyhow::Result<Value> {
    let mut total: Option<u64> = None;
    let all = crate::read::get_all(
        &mut |p: &str| {
            let v = get(p)?;
            if total.is_none() {
                total = v["total_count"].as_u64();
            }
            Ok(v)
        },
        path,
        Some("check_runs"),
    )?;
    if let Some(t) = total
        && t != all.len() as u64
    {
        anyhow::bail!(
            "{path}: read {} check runs, GitHub counts {t}; not deciding on a partial list",
            all.len()
        );
    }
    Ok(json!({ "total_count": all.len(), "check_runs": all }))
}

/// The latest run of each check name: a re-run (or a run that superseded one cancelled by a
/// newer push of the same workflow) is what counts, as it is for GitHub's required checks. Run
/// ids grow, so the highest id per name is the latest.
fn latest(v: &Value) -> anyhow::Result<Vec<generated::CheckRun>> {
    let l: generated::CheckRunsList = serde_json::from_value(v.clone())
        .map_err(|e| anyhow::anyhow!("not a check-runs list ({e})"))?;
    let mut by: std::collections::BTreeMap<String, generated::CheckRun> = Default::default();
    for r in l.check_runs {
        if by.get(&r.name).is_none_or(|x| x.id < r.id) {
            by.insert(r.name.clone(), r);
        }
    }
    Ok(by.into_values().collect())
}

/// The latest run of every check of a check-runs reply.
pub fn runs(v: &Value) -> anyhow::Result<Vec<Run>> {
    Ok(latest(v)?
        .iter()
        .map(|r| Run {
            name: r.name.clone(),
            status: r.status.to_string(),
            conclusion: r
                .conclusion
                .as_ref()
                .map(|c| c.to_string())
                .unwrap_or_default(),
            url: r.html_url.clone().unwrap_or_default(),
        })
        .collect())
}

/// The checks of one commit, from `GET …/commits/{sha}/check-runs`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Checks {
    Green,
    /// every run is green except the one check accepted as failed (by name, exactly), which failed
    Accepted(String),
    /// some are still running or queued
    Pending,
    /// names of the runs that failed (or were cancelled, timed out, need action)
    Failed(Vec<String>),
    /// nothing proved it: no check ran on it, or none succeeded (every run was skipped or
    /// neutral, as when a path filter or an `if:` turned the whole CI off for this head)
    None,
    /// checks the trunk's rules require that have no run on it at all (not queued, not started):
    /// what GitHub lists for the head looks green, but a required check has not reported
    Missing(Vec<String>),
}

impl Checks {
    /// From a check-runs reply (parsed as the generated `check-runs-list`).
    pub fn from_github(v: &Value) -> anyhow::Result<Checks> {
        let rs = latest(v)?;
        if rs.is_empty() {
            return Ok(Checks::None);
        }
        let mut failed = vec![];
        let mut pending = false;
        let mut succeeded = false;
        for r in &rs {
            let status = r.status.to_string();
            if status != "completed" {
                pending = true;
                continue;
            }
            let c = r
                .conclusion
                .as_ref()
                .map(|c| c.to_string())
                .unwrap_or_default();
            if !matches!(c.as_str(), "success" | "neutral" | "skipped") {
                failed.push(format!("{} ({c})", r.name));
            }
            succeeded |= c == "success";
        }
        Ok(if !failed.is_empty() {
            Checks::Failed(failed)
        } else if pending {
            Checks::Pending
        } else if !succeeded {
            // skipped and neutral runs do not fail a head, but they do not prove it either
            Checks::None
        } else {
            Checks::Green
        })
    }

    /// These checks, held to the trunk's `required` checks (their names, from the branch's
    /// `required_status_checks` rules): a head that reads as landable while a required check has
    /// no run in `v` (the same check-runs reply) is [`Checks::Missing`]. GitHub's own rule would
    /// hold such a merge, but `bypass_rules` skips it, so cake has to see it too.
    pub fn requiring(self, v: &Value, required: &[String]) -> anyhow::Result<Checks> {
        if !matches!(self, Checks::Green | Checks::Accepted(_)) {
            return Ok(self);
        }
        let have = runs(v)?;
        let missing: Vec<String> = required
            .iter()
            .filter(|r| !have.iter().any(|x| x.name == **r))
            .cloned()
            .collect();
        Ok(if missing.is_empty() {
            self
        } else {
            Checks::Missing(missing)
        })
    }

    /// [`Checks::from_github`], except that a failure of exactly the check `accept` (and nothing
    /// else failing or still running, and at least one other check that succeeded) is
    /// [`Checks::Accepted`].
    pub fn from_github_accepting(v: &Value, accept: Option<&str>) -> anyhow::Result<Checks> {
        let c = Checks::from_github(v)?;
        let Some(a) = accept else { return Ok(c) };
        let rs = runs(v)?;
        let others_green = rs.iter().filter(|r| r.name != a).all(|r| {
            r.status == "completed"
                && matches!(r.conclusion.as_str(), "success" | "neutral" | "skipped")
        });
        let it_failed = rs.iter().any(|r| {
            r.name == a
                && r.status == "completed"
                && !matches!(r.conclusion.as_str(), "success" | "neutral" | "skipped")
        });
        let only_it_failed =
            matches!(&c, Checks::Failed(f) if f.iter().all(|x| x.starts_with(&format!("{a} ("))));
        // the accepted failure proves nothing: another check must have succeeded
        let proved = rs
            .iter()
            .any(|r| r.name != a && r.status == "completed" && r.conclusion == "success");
        Ok(if others_green && it_failed && !proved {
            Checks::None
        } else if others_green && it_failed {
            Checks::Accepted(a.to_string())
        } else if only_it_failed {
            // the accepted failure, and the others still running
            Checks::Pending
        } else {
            c
        })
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Landing {
    /// from the bottom; the run is the leading `ready` steps
    pub steps: Vec<Step>,
    /// the one request that lands the run, if any is ready
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
}

/// The landing for `wants`' first chain. `pinned(slice)` says whether the slice is pinned;
/// `checks(sha)` gives a head commit's checks; `trunk` is the branch a bottom PR must be on.
pub fn plan_land(
    wants: &Wants,
    repo: &str,
    open: &[Pr],
    trunk: &str,
    pinned: &dyn Fn(&str) -> bool,
    checks: &mut dyn FnMut(&str) -> anyhow::Result<Checks>,
) -> anyhow::Result<Landing> {
    plan_land_after(wants, repo, open, trunk, pinned, checks, &[])
}

/// [`plan_land`], with the bottom of the chain already landed by this run (`landed`: their slices,
/// merged one at a time): the queue starts above them.
pub fn plan_land_after(
    wants: &Wants,
    repo: &str,
    open: &[Pr],
    trunk: &str,
    pinned: &dyn Fn(&str) -> bool,
    checks: &mut dyn FnMut(&str) -> anyhow::Result<Checks>,
    landed: &[String],
) -> anyhow::Result<Landing> {
    // every chain is its own queue; the first chain with a ready run gives this run's request
    // (`cake land --apply` repeats until none is ready)
    let mut all = Landing {
        steps: vec![],
        request: None,
    };
    for c in &wants.chains {
        let l = land_chain(wants, c, repo, open, trunk, pinned, checks, landed)?;
        all.steps.extend(l.steps);
        if all.request.is_none() {
            all.request = l.request;
        }
    }
    Ok(all)
}

#[allow(clippy::too_many_arguments)]
fn land_chain(
    wants: &Wants,
    chain: &[usize],
    repo: &str,
    open: &[Pr],
    trunk: &str,
    pinned: &dyn Fn(&str) -> bool,
    checks: &mut dyn FnMut(&str) -> anyhow::Result<Checks>,
    landed: &[String],
) -> anyhow::Result<Landing> {
    let mut steps = vec![];
    let mut top: Option<&Pr> = None;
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
                    Checks::None => Some("no check succeeded on its head (none ran, or every run was skipped or neutral)".to_string()),
                    Checks::Failed(f) => Some(format!("checks failed: {}", f.join(", "))),
                    Checks::Missing(m) => Some(format!(
                        "a required check has not reported on its head: {}",
                        m.join(", ")
                    )),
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
    // the accepted failure is a required check, so the merge passes the rules, on the record; GitHub
    // lets rules be bypassed only for the bottom-most unmerged PR of a stack (measured 2026-10-29:
    // 400 "Rules can only be bypassed when merging the bottom-most unmerged pull request in the
    // stack"), so such a run lands one PR at a time from the bottom (`cake land --apply` repeats)
    // and a stacked merge-async on the top PR can fail a branch's required_signatures rule
    // (measured 2026-10-29, bdelanghe/home #870 over #866: "Commits must have verified
    // signatures."), while the squash of a single PR is GitHub-signed: so every run lands one PR
    // at a time from the bottom, each a signed squash
    let _ = accepted;
    let target = top.and(chain.first().and_then(|&i| {
        open.iter()
            .find(|p| p.head == wants.list[i].head && p.state == "open")
    }));
    let request = target.map(|p| {
        let mut body = if accepted.is_empty() {
            json!({ "merge_method": "squash", "sha": p.head_sha })
        } else {
            json!({ "merge_method": "squash", "sha": p.head_sha, "bypass_rules": true })
        };
        // derived text: the squash says the checked words, whatever the repository's squash
        // setting would have put there
        let w = chain.first().map(|&i| &wants.list[i]);
        if let Some((w, commit)) = w.and_then(|w| Some((w, w.commit.as_ref()?))) {
            body["commit_title"] = json!(format!("{} (#{})", w.title, p.number));
            body["commit_message"] = json!(commit);
        }
        Request {
            method: "PUT".into(),
            path: format!("/repos/{repo}/pulls/{}/merge-async", p.number),
            body,
            slice: None,
        }
    });
    Ok(Landing { steps, request })
}
