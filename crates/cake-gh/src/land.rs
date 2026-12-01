//! GitHub's side of `cake land`: check runs read from `GET …/commits/{sha}/check-runs`, and the one
//! `PUT …/pulls/{n}/merge-async` a [`Merge`] becomes (`merge_method = squash`, GitHub signs a
//! squash; docs/signing.md; `sha` = the head as checked, so a push after the check makes GitHub
//! refuse instead of landing unchecked code). The queue itself is `cake_forge::plan_land`.

use serde::Serialize;
use serde_json::{Value, json};

use crate::{Request, Wants, generated, Pr};
pub use cake_forge::{CheckRun as Run, Checks, Merge, Step};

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

/// Checks from a GitHub check-runs reply.
pub trait ChecksFromGithub: Sized {
    /// From a check-runs reply (parsed as the generated `check-runs-list`).
    fn from_github(v: &Value) -> anyhow::Result<Self>;
    /// [`ChecksFromGithub::from_github`], except that a failure of exactly the check `accept` (and
    /// nothing else failing or still running) is `Checks::Accepted`.
    fn from_github_accepting(v: &Value, accept: Option<&str>) -> anyhow::Result<Self>;
}

impl ChecksFromGithub for Checks {
    fn from_github(v: &Value) -> anyhow::Result<Checks> {
        Ok(Checks::from_runs(&runs(v)?, None))
    }

    fn from_github_accepting(v: &Value, accept: Option<&str>) -> anyhow::Result<Checks> {
        Ok(Checks::from_runs(&runs(v)?, accept))
    }
}

/// The request that lands `m` on `repo`.
pub fn merge_request(repo: &str, m: &Merge) -> Request {
    let mut body = json!({ "merge_method": "squash", "sha": m.head_sha });
    if m.bypass_rules {
        body["bypass_rules"] = json!(true);
    }
    if let Some(msg) = &m.commit_message {
        body["commit_message"] = json!(msg);
    }
    Request {
        method: "PUT".into(),
        path: format!("/repos/{repo}/pulls/{}/merge-async", m.number),
        body,
        slice: None,
    }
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
    let l = cake_forge::plan_land_after(wants, open, trunk, pinned, checks, landed)?;
    Ok(Landing {
        steps: l.steps,
        request: l.merge.as_ref().map(|m| merge_request(repo, m)),
    })
}
