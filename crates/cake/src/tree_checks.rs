//! `cake tree-checks`: the runs of one check on one tree, keyed by the tree and never by the commit
//! (cake_core::idem). Reads only.
//!
//! GitHub keys check runs by commit alone and has no lookup by tree, so cake's own record of what it
//! served (`served-trees.jsonl` in the serve state, one {commit, tree} line per pushed slice) says
//! which commits carried the tree. For each, GitHub is asked for the commit's tree (a record that
//! does not match is reported, its runs not counted) and for the check's runs on it, filtered to
//! the check's name. The commit is shown only as a locator.

use anyhow::Result;
use cake_core::idem::{CheckOnTree, commits_with_tree};
use serde_json::{Value, json};

/// The check's runs on `c.tree`, from every commit `served` (the served-trees lines) records for it.
/// A commit GitHub cannot read is reported with why, and the others still answer.
pub fn resolve(get: &mut dyn FnMut(&str) -> Result<Value>, served: &str, c: &CheckOnTree) -> Value {
    let commits = commits_with_tree(served, &c.repo, &c.tree);
    let mut runs: Vec<Value> = vec![];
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
        match cake_gh::land::check_runs(&mut |p: &str| get(p), &path) {
            Err(e) => problems.push(json!({"commit": commit, "why": format!("{e:#}")})),
            Ok(v) => runs.extend(
                v["check_runs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["name"] == c.check.as_str() && r["head_sha"] == commit.as_str())
                    .map(|r| {
                        json!({
                            "id": r["id"],
                            "status": r["status"],
                            "conclusion": r["conclusion"],
                            "app": r["app"]["slug"],
                            "started_at": r["started_at"],
                            "completed_at": r["completed_at"],
                            "url": r["html_url"],
                            "commit": commit,
                        })
                    }),
            ),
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
        "problems": problems,
    })
}

/// The answer as lines, one per run, then one per problem.
pub fn lines(v: &Value) -> Vec<String> {
    let mut out = vec![v["check"].as_str().unwrap_or("").to_string()];
    let runs = v["runs"].as_array().cloned().unwrap_or_default();
    if v["commits"].as_array().is_none_or(|c| c.is_empty()) {
        out.push("cake served no commit with this tree, so it knows no run on it".into());
    } else if runs.is_empty() {
        out.push("no run of this check on any commit cake served with this tree".into());
    }
    for r in &runs {
        let state = r["conclusion"]
            .as_str()
            .or(r["status"].as_str())
            .unwrap_or("unknown");
        out.push(format!(
            "{state}: run {} by {}, {} (on commit {})",
            r["id"],
            r["app"].as_str().unwrap_or("?"),
            r["url"].as_str().unwrap_or(""),
            r["commit"].as_str().unwrap_or("")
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
        }
        .line()
        .unwrap()
    }

    #[test]
    fn runs_on_every_commit_with_the_tree_and_none_from_a_stray_record() {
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
            let sha = p.split('/').nth(5).unwrap();
            assert!(p.contains("check_name=bazel"), "{p}");
            let conclusion = if sha == a { "failure" } else { "success" };
            let url = format!("https://github.com/x/{sha}");
            let mut l = vec![json!({
                "id": 1,
                "name": "bazel",
                "head_sha": sha,
                "status": "completed",
                "conclusion": conclusion,
                "app": {"slug": "github-actions"},
                "html_url": url,
            })];
            // another check of the same name prefix, or another commit's run, is not this one
            l.push(json!({"id": 2, "name": "bazel-lint", "head_sha": sha}));
            Ok(json!({"total_count": l.len(), "check_runs": l}))
        };
        let v = resolve(&mut get, &served, &c);
        assert_eq!(
            v["check"],
            "https://idem.is/check/empathic/clax/bazel/swh:1:dir:2f5a0761c2f8729d2b4fd5a929d1648f5cba9ec6"
        );
        let runs = v["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0]["conclusion"], "failure");
        assert_eq!(runs[0]["commit"], a.as_str());
        assert_eq!(runs[1]["conclusion"], "success");
        assert_eq!(v["problems"][0]["commit"], stray.as_str());
        // the stray commit's runs were never asked for
        assert!(
            !asked
                .iter()
                .any(|p| p.contains(&format!("{stray}/check-runs")))
        );
        let text = lines(&v);
        assert!(
            text[1].starts_with("failure: run 1 by github-actions"),
            "{text:?}"
        );
    }

    #[test]
    fn a_tree_cake_never_served_says_so_and_reads_nothing() {
        let c = CheckOnTree::new("empathic/clax", "bazel", &"d".repeat(40)).unwrap();
        let mut get = |p: &str| -> Result<Value> { panic!("read {p}") };
        let v = resolve(&mut get, &rec(&"a".repeat(40)), &c);
        assert!(lines(&v)[1].starts_with("cake served no commit with this tree"));
    }
}
