//! `cake tree-checks`: the runs of one check on one tree, keyed by the tree and never by the commit
//! (cake_core::idem). Reads only.
//!
//! GitHub keys check runs by commit alone and has no lookup by tree, so cake's own record of what it
//! served (`served-trees.jsonl` in the serve state, one {commit, tree} line per pushed slice) says
//! which commits carried the tree. For each, GitHub is asked for the commit's tree (a record that
//! does not match is reported, its runs not counted) and for the check's runs on it, filtered to
//! the check's name. The commit is shown only as a locator.
//!
//! The URI names the tree a run TESTED, which is not always the commit's tree. A run counts for it
//! only when its event checks out the commit itself (push, workflow_dispatch, schedule,
//! merge_group, ...). A `pull_request` run tests `refs/pull/N/merge`, the head merged into the base
//! tip at run time; GitHub keeps neither that merge commit (the ref is rewritten as the base moves)
//! nor the base tip a run saw (a check run's `pull_requests[].base.sha` is the pull request's,
//! which lags: on empathic/clax #294 it said be636f3b while refs/pull/294/merge sat on 76d7f56a,
//! a tree other than the head's). So such a run is listed apart, as a merge whose tree is not
//! recorded, and never counted as a run on this tree. A `pull_request_target` run tests the base;
//! a run no Actions workflow made has inputs cake cannot see. Both are listed apart too.

use anyhow::Result;
use cake_core::idem::{CheckOnTree, commits_with_tree};
use serde_json::{Value, json};
use std::collections::HashMap;

/// What a run tested, by the event of the workflow run that made it (`None`: not an Actions run).
pub fn tested(event: Option<&str>) -> (&'static str, bool) {
    match event {
        None => (
            "unknown: not a GitHub Actions run, so what it checked out is not known",
            false,
        ),
        Some("pull_request") => (
            "a merge of this commit into its base tip at run time (refs/pull/N/merge); GitHub does not record that merge's tree",
            false,
        ),
        Some("pull_request_target") => ("the base branch, not this commit", false),
        Some(_) => ("this commit's tree", true),
    }
}

/// The check's runs on `c.tree`, from every commit `served` (the served-trees lines) records for it.
/// A commit GitHub cannot read is reported with why, and the others still answer.
pub fn resolve(get: &mut dyn FnMut(&str) -> Result<Value>, served: &str, c: &CheckOnTree) -> Value {
    let commits = commits_with_tree(served, &c.repo, &c.tree);
    let mut runs: Vec<Value> = vec![];
    let mut other: Vec<Value> = vec![];
    let mut problems: Vec<Value> = vec![];
    for commit in &commits {
        let tree = get(&format!("/repos/{}/git/commits/{commit}", c.repo))
            .map(|v| v["tree"]["sha"].as_str().unwrap_or("").to_ascii_lowercase());
        match tree {
            Err(e) => {
                problems.push(json!({"commit": commit, "why": format!("{e:#}")}));
                continue;
            }
            Ok(t) if t != c.tree => {
                problems.push(json!({"commit": commit, "why": format!("GitHub has its tree as {t:?}, not this tree; its runs are not counted")}));
                continue;
            }
            Ok(_) => {}
        }
        let path = format!(
            "/repos/{}/commits/{commit}/check-runs?check_name={}",
            c.repo,
            cake_gh::read::enc(&c.check)
        );
        let list = match cake_gh::land::check_runs(&mut |p: &str| get(p), &path) {
            Err(e) => {
                problems.push(json!({"commit": commit, "why": format!("{e:#}")}));
                continue;
            }
            Ok(v) => v["check_runs"].as_array().cloned().unwrap_or_default(),
        };
        let mine: Vec<&Value> = list
            .iter()
            .filter(|r| r["name"] == c.check.as_str() && r["head_sha"] == commit.as_str())
            .collect();
        if mine.is_empty() {
            continue;
        }
        // the event of each workflow run on the commit, by its check suite: what was checked out
        let wf = cake_gh::read::get_all(
            &mut |p: &str| get(p),
            &format!("/repos/{}/actions/runs?head_sha={commit}", c.repo),
            Some("workflow_runs"),
        );
        let events: HashMap<u64, String> = match wf {
            Err(e) => {
                problems.push(json!({"commit": commit, "why": format!("its workflow runs could not be read, so no run is counted: {e:#}")}));
                HashMap::new()
            }
            Ok(l) => l
                .iter()
                .filter_map(|w| {
                    Some((
                        w["check_suite_id"].as_u64()?,
                        w["event"].as_str()?.to_string(),
                    ))
                })
                .collect(),
        };
        for r in mine {
            let event = r["check_suite"]["id"]
                .as_u64()
                .and_then(|s| events.get(&s))
                .map(String::as_str);
            let (what, on_tree) = tested(event);
            let row = json!({
                "id": r["id"],
                "status": r["status"],
                "conclusion": r["conclusion"],
                "app": r["app"]["slug"],
                "event": event,
                "tested": what,
                "started_at": r["started_at"],
                "completed_at": r["completed_at"],
                "url": r["html_url"],
                "commit": commit,
            });
            if on_tree {
                runs.push(row);
            } else {
                other.push(row);
            }
        }
    }
    json!({
        "check": c.uri(),
        "curie": c.curie(),
        "tree": c.tree_swhid(),
        "repo": c.repo,
        "name": c.check,
        "commits": commits,
        "runs": runs,
        "not_on_this_tree": other,
        "problems": problems,
    })
}

fn run_line(r: &Value) -> String {
    let state = r["conclusion"]
        .as_str()
        .or(r["status"].as_str())
        .unwrap_or("unknown");
    format!(
        "{state}: run {} by {} ({}), {} (on commit {})",
        r["id"],
        r["app"].as_str().unwrap_or("?"),
        r["event"].as_str().unwrap_or("no workflow event"),
        r["url"].as_str().unwrap_or(""),
        r["commit"].as_str().unwrap_or("")
    )
}

/// The answer as lines: the runs on this tree, then the runs that tested something else, then
/// the problems.
pub fn lines(v: &Value) -> Vec<String> {
    let mut out = vec![v["check"].as_str().unwrap_or("").to_string()];
    let runs = v["runs"].as_array().cloned().unwrap_or_default();
    if v["commits"].as_array().is_none_or(|c| c.is_empty()) {
        out.push("cake served no commit with this tree, so it knows no run on it".into());
    } else if runs.is_empty() {
        out.push("no run of this check is known to have tested this tree".into());
    }
    out.extend(runs.iter().map(run_line));
    for r in v["not_on_this_tree"].as_array().into_iter().flatten() {
        out.push(format!(
            "not counted: {}; it tested {}",
            run_line(r),
            r["tested"].as_str().unwrap_or("")
        ));
    }
    for p in v["problems"].as_array().into_iter().flatten() {
        out.push(format!(
            "not read: commit {}: {}",
            p["commit"].as_str().unwrap_or(""),
            p["why"].as_str().unwrap_or("")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cake_core::idem::ServedTree;

    const TREE: &str = "2f5a0761c2f8729d2b4fd5a929d1648f5cba9ec6";

    fn rec(commit: &str) -> String {
        ServedTree {
            repo: "empathic/clax".into(),
            slice: "pay".into(),
            branch: "pr/pay".into(),
            commit: commit.into(),
            tree: TREE.into(),
            base: None,
        }
        .line()
        .unwrap()
    }

    #[test]
    fn push_runs_count_and_pull_request_runs_are_listed_apart() {
        let (a, b, stray) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let served = [rec(&a), rec(&b), rec(&stray)].concat();
        let c = CheckOnTree::new("empathic/clax", "bazel", TREE).unwrap();
        let mut asked: Vec<String> = vec![];
        let mut get = |p: &str| -> Result<Value> {
            asked.push(p.to_string());
            if let Some(sha) = p.strip_prefix("/repos/empathic/clax/git/commits/") {
                let tree = if sha == stray {
                    "0".repeat(40)
                } else {
                    TREE.to_string()
                };
                return Ok(json!({"sha": sha, "tree": {"sha": tree}}));
            }
            if p.starts_with("/repos/empathic/clax/actions/runs?head_sha=") {
                // suite 10 is a push run, suite 20 a pull_request run; one page
                let l = vec![
                    json!({"check_suite_id": 10, "event": "push"}),
                    json!({"check_suite_id": 20, "event": "pull_request"}),
                ];
                return Ok(json!({"total_count": 2, "workflow_runs": l}));
            }
            let sha = p.split('/').nth(5).unwrap();
            assert!(p.contains("check_name=bazel"), "{p}");
            // on a: a failed push run; on b: a passing pull_request run, and a run of another app
            let (conclusion, suite) = if sha == a {
                ("failure", 10)
            } else {
                ("success", 20)
            };
            let url = format!("https://github.com/x/{sha}");
            let mut l = vec![json!({
                "id": 1,
                "name": "bazel",
                "head_sha": sha,
                "status": "completed",
                "conclusion": conclusion,
                "check_suite": {"id": suite},
                "app": {"slug": "github-actions"},
                "html_url": url,
            })];
            l.push(json!({"id": 3, "name": "bazel", "head_sha": sha, "check_suite": {"id": 99}, "app": {"slug": "other"}}));
            // another check whose name starts the same is not this one
            l.push(json!({"id": 2, "name": "bazel-lint", "head_sha": sha}));
            Ok(json!({"total_count": l.len(), "check_runs": l}))
        };
        let v = resolve(&mut get, &served, &c);
        assert_eq!(
            v["check"],
            "https://idem.is/check/empathic/clax/bazel/swh:1:dir:2f5a0761c2f8729d2b4fd5a929d1648f5cba9ec6"
        );
        let runs = v["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1, "{v}");
        assert_eq!(runs[0]["conclusion"], "failure");
        assert_eq!(runs[0]["event"], "push");
        assert_eq!(runs[0]["commit"], a.as_str());
        let other = v["not_on_this_tree"].as_array().unwrap();
        let ids: Vec<(u64, Value)> = other
            .iter()
            .map(|r| (r["id"].as_u64().unwrap(), r["event"].clone()))
            .collect();
        assert_eq!(
            ids,
            vec![
                (3, Value::Null),
                (1, json!("pull_request")),
                (3, Value::Null)
            ]
        );
        assert_eq!(v["problems"][0]["commit"], stray.as_str());
        // the stray commit's runs were never asked for
        assert!(
            !asked
                .iter()
                .any(|p| p.contains(&format!("{stray}/check-runs")))
        );
        let text = lines(&v);
        assert!(
            text[1].starts_with("failure: run 1 by github-actions (push)"),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|l| l.starts_with("not counted: success: run 1")
                    && l.contains("refs/pull/N/merge")),
            "{text:?}"
        );
    }

    #[test]
    fn what_each_event_tested() {
        assert!(tested(Some("push")).1);
        assert!(tested(Some("workflow_dispatch")).1);
        assert!(tested(Some("merge_group")).1);
        assert!(!tested(Some("pull_request")).1);
        assert!(!tested(Some("pull_request_target")).1);
        assert!(!tested(None).1);
    }

    #[test]
    fn a_tree_cake_never_served_says_so_and_reads_nothing() {
        let c = CheckOnTree::new("empathic/clax", "bazel", &"d".repeat(40)).unwrap();
        let mut get = |p: &str| -> Result<Value> { panic!("read {p}") };
        let v = resolve(&mut get, &rec(&"a".repeat(40)), &c);
        assert!(lines(&v)[1].starts_with("cake served no commit with this tree"));
    }
}
