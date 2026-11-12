//! `cake fetch` and `cake status`: cake is the one reader of GitHub in the workflow. Every read
//! here is a GET through a caller-supplied `get` (the `cake-gh` client: `gh api`, or a fakehub), so
//! no other tool needs a token or a `gh` call to see the plan's pull requests.

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::{flatten, land};

/// One GET: the JSON body of a 2xx, an error otherwise.
pub type Get<'a> = &'a mut dyn FnMut(&str) -> Result<Value>;

/// Percent-encode `s` for a URL path segment or query value (everything but unreserved
/// characters), so a branch like `wip/x` is one segment.
pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

const PAGE: usize = 100;

/// Every element of a list endpoint, 100 a page until a short page: `key` is the array's name in
/// an object reply (`check_runs`), or `None` when the reply is the array. gh's default is 30 a
/// page, so one GET would silently drop the rest.
pub fn get_all(get: Get, path: &str, key: Option<&str>) -> Result<Vec<Value>> {
    let sep = if path.contains('?') { '&' } else { '?' };
    let mut all = vec![];
    for page in 1.. {
        let v = get(&format!("{path}{sep}per_page={PAGE}&page={page}"))?;
        let items = match key {
            Some(k) => v[k].as_array(),
            None => v.as_array(),
        }
        .ok_or_else(|| anyhow::anyhow!("{path}: not a list"))?;
        let n = items.len();
        all.extend(items.iter().cloned());
        if n < PAGE {
            break;
        }
    }
    Ok(all)
}

/// What is open for the branches `heads` (each looked up by head, so a repository with more open
/// PRs than one page holds is read exactly), and the stacks those PRs are in. The PRs are the raw
/// elements of `GET …/pulls?state=open`, the stacks of `GET …/stacks`: what `ice --check --open`
/// and `serve pr --update --open` read.
pub fn fetch(get: Get, repo: &str, heads: &[String]) -> Result<(Vec<Value>, Vec<Value>)> {
    let owner = repo.split('/').next().unwrap_or("");
    let mut open: Vec<Value> = vec![];
    for h in heads {
        let path = format!("/repos/{repo}/pulls?head={}%3A{}&state=open", enc(owner), enc(h));
        open.extend(get_all(get, &path, None)?);
    }
    let mut stacks: Vec<Value> = vec![];
    for p in &open {
        let Some(n) = p["number"].as_u64() else {
            continue;
        };
        if stacks.iter().any(|s| {
            s["pull_requests"]
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x["number"] == n))
        }) {
            continue;
        }
        stacks.extend(get_all(
            get,
            &format!("/repos/{repo}/stacks?pull_request={n}"),
            None,
        )?);
    }
    Ok((open, stacks))
}

/// One check of a PR's head commit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckStatus {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    /// the branch's rules require this check
    pub required: bool,
}

/// One slice and what GitHub says of its PR.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SliceStatus {
    pub slice: String,
    pub branch: String,
    /// `None`: no open PR for the branch
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// `open`, or `none` when the slice has no open PR
    pub state: String,
    pub draft: bool,
    /// GitHub's `mergeable`; `None` while it is still computing
    pub mergeable: Option<bool>,
    /// GitHub's `mergeable_state` (clean, blocked, behind, dirty, unstable, draft, unknown, …)
    pub merge_state: String,
    /// every check of the head commit (the latest run of each name), then the required ones that
    /// have not run at all (status `missing`)
    pub checks: Vec<CheckStatus>,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED (reviewers requested, none decided) or NONE
    pub review_decision: String,
}

/// The names of the status checks the rules of `branch` require (`required_status_checks` rules).
pub fn required_checks(rules: &Value) -> Vec<String> {
    let mut names: Vec<String> = flatten(rules)
        .into_iter()
        .filter(|r| r["type"] == "required_status_checks")
        .flat_map(|r| {
            r["parameters"]["required_status_checks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["context"].as_str().map(str::to_string))
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Each reviewer's latest decisive review (APPROVED, CHANGES_REQUESTED, DISMISSED) decides; any
/// standing change request blocks; else an approval approves; else requested reviewers make it
/// REVIEW_REQUIRED.
pub fn review_decision(reviews: &Value, requested: usize) -> String {
    let mut latest: std::collections::BTreeMap<String, String> = Default::default();
    for r in flatten(reviews) {
        let state = r["state"].as_str().unwrap_or("");
        if !matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            continue;
        }
        let who = r["user"]["login"].as_str().unwrap_or("").to_string();
        latest.insert(who, state.to_string());
    }
    let any = |s: &str| latest.values().any(|v| v == s);
    if any("CHANGES_REQUESTED") {
        "CHANGES_REQUESTED"
    } else if any("APPROVED") {
        "APPROVED"
    } else if requested > 0 {
        "REVIEW_REQUIRED"
    } else {
        "NONE"
    }
    .into()
}

/// Per slice (`slices`: id and head branch, in plan order), what GitHub says of its open PR in
/// `open` (from [`fetch`]): state, draft, mergeability, checks (required or not) and reviews.
pub fn status(
    get: Get,
    repo: &str,
    slices: &[(String, String)],
    open: &[Value],
) -> Result<Vec<SliceStatus>> {
    let mut required_of: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut out = vec![];
    for (slice, branch) in slices {
        let Some(p) = open.iter().find(|p| p["head"]["ref"] == *branch) else {
            out.push(SliceStatus {
                slice: slice.clone(),
                branch: branch.clone(),
                pr: None,
                state: "none".into(),
                draft: false,
                mergeable: None,
                merge_state: String::new(),
                checks: vec![],
                review_decision: "NONE".into(),
            });
            continue;
        };
        let n = p["number"].as_u64().unwrap_or(0);
        let base = p["base"]["ref"].as_str().unwrap_or("").to_string();
        let sha = p["head"]["sha"].as_str().unwrap_or("").to_string();
        // the list omits mergeable; the single PR has it
        let one = get(&format!("/repos/{repo}/pulls/{n}"))?;
        if !required_of.contains_key(&base) {
            let rules = get_all(
                get,
                &format!("/repos/{repo}/rules/branches/{}", enc(&base)),
                None,
            )?;
            required_of.insert(base.clone(), required_checks(&Value::Array(rules)));
        }
        let required = &required_of[&base];
        let check_runs = get_all(
            get,
            &format!("/repos/{repo}/commits/{}/check-runs", enc(&sha)),
            Some("check_runs"),
        )?;
        let runs = land::runs(&serde_json::json!({ "total_count": check_runs.len(), "check_runs": check_runs }))?;
        let mut checks: Vec<CheckStatus> = runs
            .into_iter()
            .map(|r| CheckStatus {
                required: required.contains(&r.name),
                name: r.name,
                status: r.status,
                conclusion: r.conclusion,
            })
            .collect();
        for r in required {
            if !checks.iter().any(|c| &c.name == r) {
                checks.push(CheckStatus {
                    name: r.clone(),
                    status: "missing".into(),
                    conclusion: String::new(),
                    required: true,
                });
            }
        }
        let reviews = Value::Array(get_all(
            get,
            &format!("/repos/{repo}/pulls/{n}/reviews"),
            None,
        )?);
        let requested = p["requested_reviewers"].as_array().map_or(0, Vec::len);
        out.push(SliceStatus {
            slice: slice.clone(),
            branch: branch.clone(),
            pr: Some(n),
            state: one["state"].as_str().unwrap_or("").into(),
            draft: one["draft"].as_bool().unwrap_or(false),
            mergeable: one["mergeable"].as_bool(),
            merge_state: one["mergeable_state"].as_str().unwrap_or("").into(),
            checks,
            review_decision: review_decision(&reviews, requested),
        });
    }
    Ok(out)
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
