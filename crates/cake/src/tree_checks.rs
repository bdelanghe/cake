//! `cake tree-checks`: the runs of one check on one tree, keyed by the tree and never by the commit
//! (cake_core::idem). Reads only.
//!
//! GitHub keys check runs by commit alone and has no lookup by tree, so cake's own record of what it
//! served (`served-trees.jsonl` in the serve state, one line per pushed slice) says which commits
//! carried the tree. For each, GitHub is asked for the commit's tree (a record that does not match
//! is reported, its runs not counted) and for the check runs on it named as the job. The commit is
//! shown only as a locator.
//!
//! Which runs are the check's: a check run carries its job's name and its app, not its workflow
//! file. For a workflow check, the commit's workflow runs (`actions/runs?head_sha=`) give each
//! check suite's workflow `path` and `event`: a run is this check's only when its suite's workflow
//! is `.github/workflows/<file>` (two workflows may share a job name). For an app check, the run's
//! `app.slug` is the app.
//!
//! The URI names the tree a run TESTED, which is not always the commit's tree. A run counts for it
//! only when its event checks out the commit itself (push, workflow_dispatch, schedule,
//! merge_group, ...). A `pull_request` run tests `refs/pull/N/merge`, the head merged into the base
//! tip at run time; GitHub keeps neither that merge commit (the ref is rewritten as the base moves)
//! nor the base tip a run saw (a check run's `pull_requests[].base.sha` is the pull request's,
//! which lags: on empathic/clax #294 it said be636f3b while refs/pull/294/merge sat on 76d7f56a,
//! a tree other than the head's). So such a run is listed apart, as a merge whose tree is not
//! recorded, and never counted as a run on this tree. A `pull_request_target` run tests the base;
//! an app's check checks out what its app chooses, which cake cannot see. Both are listed apart.
//!
//! Each run, counted or not, carries `provenance`: an in-toto Statement v1 with a SLSA provenance
//! v1 predicate whose subject is the tree (digest `gitTree`), built only from fields GitHub returns
//! (check run, workflow run, `actions/jobs/{id}`, the run's artifacts) and cake's record (workflow
//! blob, base). What neither GitHub nor Blacksmith exposes is named in `not_exposed`, not invented.

use anyhow::Result;
use cake_core::idem::{CheckOnTree, Defined, WORKFLOWS, served_with_tree, workflow_swhid};
use serde_json::{Value, json};
use std::collections::HashMap;

/// What a run tested, by the event of the workflow run that made it (`None`: not an Actions run),
/// and whether that is the commit's own tree.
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
    let records = served_with_tree(served, &c.repo, &c.tree);
    let commits: Vec<String> = records.iter().map(|r| r.commit.clone()).collect();
    let mut runs: Vec<Value> = vec![];
    let mut other: Vec<Value> = vec![];
    let mut problems: Vec<Value> = vec![];
    // the workflow file's own id, from what cake recorded of the tree (the same blob for every
    // commit: the tree fixes it)
    let workflow = match &c.defined {
        Defined::Workflow(f) => records
            .iter()
            .flat_map(|r| r.workflows.iter())
            .find(|w| w.file == *f)
            .and_then(|w| workflow_swhid(&w.blob, &c.repo, f).ok()),
        Defined::App(_) => None,
    };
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
            cake_gh::read::enc(&c.job)
        );
        let list = match cake_gh::land::check_runs(&mut |p: &str| get(p), &path) {
            Err(e) => {
                problems.push(json!({"commit": commit, "why": format!("{e:#}")}));
                continue;
            }
            Ok(v) => v["check_runs"].as_array().cloned().unwrap_or_default(),
        };
        let named: Vec<&Value> = list
            .iter()
            .filter(|r| r["name"] == c.job.as_str() && r["head_sha"] == commit.as_str())
            .collect();
        if named.is_empty() {
            continue;
        }
        let base = records
            .iter()
            .find(|r| r.commit == *commit)
            .and_then(|r| r.base.clone());
        // each check suite's workflow run (path, event, run id, attempt), for a workflow check
        let mut suites: HashMap<u64, Value> = HashMap::new();
        if let Defined::Workflow(_) = &c.defined {
            match cake_gh::read::get_all(
                &mut |p: &str| get(p),
                &format!("/repos/{}/actions/runs?head_sha={commit}", c.repo),
                Some("workflow_runs"),
            ) {
                Err(e) => {
                    problems.push(json!({"commit": commit, "why": format!("its workflow runs could not be read, so no run of it is matched to the workflow: {e:#}")}));
                    continue;
                }
                Ok(l) => suites.extend(
                    l.iter()
                        .filter_map(|w| Some((w["check_suite_id"].as_u64()?, w.clone()))),
                ),
            }
        }
        for r in named {
            let wrun = match &c.defined {
                Defined::Workflow(f) => {
                    let suite = r["check_suite"]["id"].as_u64().and_then(|s| suites.get(&s));
                    match suite {
                        // the job of this workflow file; a job of the same name in another
                        // workflow, or an app's check of that name, is another check
                        Some(w)
                            if w["path"].as_str().and_then(|p| p.strip_prefix(WORKFLOWS))
                                == Some(f.as_str()) =>
                        {
                            Some(w)
                        }
                        _ => continue,
                    }
                }
                Defined::App(slug) => {
                    if r["app"]["slug"] != slug.as_str() {
                        continue;
                    }
                    None
                }
            };
            let event = wrun.and_then(|w| w["event"].as_str());
            let (what, on_tree) = tested(event);
            // an Actions check run's id is its job's id; the job carries the runner, the steps and
            // the times, the run its artifacts. Unread, the statement says so.
            let mut unread: Vec<String> = vec![];
            let mut read = |p: String, unread: &mut Vec<String>| match get(&p) {
                Ok(v) => Some(v),
                Err(e) => {
                    unread.push(format!("{p}: {e:#}"));
                    None
                }
            };
            let (job, artifacts) = match (wrun, r["id"].as_u64()) {
                (Some(w), Some(id)) => (
                    read(format!("/repos/{}/actions/jobs/{id}", c.repo), &mut unread),
                    w["id"].as_u64().and_then(|run| {
                        read(
                            format!("/repos/{}/actions/runs/{run}/artifacts", c.repo),
                            &mut unread,
                        )
                    }),
                ),
                _ => (None, None),
            };
            let statement = provenance(&Ran {
                check: c,
                workflow: workflow.as_deref(),
                commit,
                base: base.as_deref(),
                check_run: r,
                workflow_run: wrun,
                job: job.as_ref(),
                artifacts: artifacts.as_ref(),
                unread,
            });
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
                "provenance": statement,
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
        "workflow": workflow,
        "repo": c.repo,
        "defined": c.defined,
        "job": c.job,
        "commits": commits,
        "runs": runs,
        "not_on_this_tree": other,
        "problems": problems,
    })
}

/// One run as GitHub gave it, with what cake recorded of the commit it ran on.
pub struct Ran<'a> {
    pub check: &'a CheckOnTree,
    /// the workflow file's swh:1:cnt id, from cake's record
    pub workflow: Option<&'a str>,
    pub commit: &'a str,
    /// the commit cake served the slice onto, from cake's record
    pub base: Option<&'a str>,
    pub check_run: &'a Value,
    /// `actions/runs?head_sha=` entry of the run's check suite
    pub workflow_run: Option<&'a Value>,
    /// `actions/jobs/{id}`
    pub job: Option<&'a Value>,
    /// `actions/runs/{run}/artifacts`
    pub artifacts: Option<&'a Value>,
    /// reads that failed, so their fields are missing
    pub unread: Vec<String>,
}

/// What neither GitHub's API nor Blacksmith's gives for a run, so no statement carries it.
pub const NOT_EXPOSED: [&str; 4] = [
    "exit code: GitHub's job and its steps carry a conclusion only; a code appears only in the log text",
    "runner image digest: GitHub gives the runner's name, group and labels, Blacksmith its label; neither gives the image's digest",
    "test report: GitHub has none (only check-run output and annotations); Blacksmith's get_job_tests has one, and cake has no Blacksmith client",
    "cache keys read and written: GitHub lists a repository's caches, not what a run read or wrote; Blacksmith's caches are on its side",
];

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str()
}

/// The run as an in-toto Statement v1 with a SLSA provenance v1 predicate, whose subject is the
/// tree. Every field is one GitHub returned or cake recorded; a field neither has is left out and
/// named in `not_exposed`, a read that failed in `unread`.
pub fn provenance(x: &Ran) -> Value {
    let c = x.check;
    let repo = &c.repo;
    let wr = x.workflow_run.unwrap_or(&Value::Null);
    let job = x.job.unwrap_or(&Value::Null);
    let cr = x.check_run;
    let event = s(wr, "event");
    let (_, on_tree) = tested(event);
    let pr = &wr["pull_requests"][0];
    let git = |rev: &str| format!("git+https://github.com/{repo}@{rev}");

    let mut deps = vec![json!({
        "uri": c.tree_swhid(),
        "digest": {"gitTree": c.tree},
        "annotations": {"tested": on_tree},
    })];
    deps.push(json!({
        "name": "commit",
        "uri": git(x.commit),
        "digest": {"gitCommit": x.commit},
        "annotations": {"role": "locator: GitHub keys the run by it"},
    }));
    if let Some(b) = x.base {
        deps.push(json!({
            "name": "base",
            "uri": git(b),
            "digest": {"gitCommit": b},
            "annotations": {"source": "cake's served-trees record: the commit cake served the slice onto"},
        }));
    }
    let mut not_exposed: Vec<String> = NOT_EXPOSED.iter().map(|n| n.to_string()).collect();
    if event == Some("pull_request") {
        let n = pr["number"]
            .as_u64()
            .map_or("N".to_string(), |n| n.to_string());
        deps.push(json!({
            "name": "merge",
            "uri": git(&format!("refs/pull/{n}/merge")),
            "annotations": {"recorded": false},
        }));
        not_exposed.push(
            "the merge tree and base tip a pull_request run tested: GitHub keeps neither".into(),
        );
    }

    let (defined, builder_id) = match &c.defined {
        Defined::Workflow(f) => (
            json!({"path": format!("{WORKFLOWS}{f}"), "swhid": x.workflow}),
            match (s(job, "runner_group_name"), job["labels"].as_array()) {
                (Some(g), Some(l)) => {
                    let labels: Vec<&str> = l.iter().filter_map(|v| v.as_str()).collect();
                    format!(
                        "https://idem.is/runner/{repo}/{}/{}",
                        cake_gh::read::enc(g),
                        cake_gh::read::enc(&labels.join(","))
                    )
                }
                _ => "https://github.com/apps/github-actions".to_string(),
            },
        ),
        Defined::App(slug) => (
            json!({"app": slug}),
            format!("https://github.com/apps/{slug}"),
        ),
    };
    let mut version = serde_json::Map::new();
    for k in ["runner_name", "runner_group_name"] {
        if let Some(v) = s(job, k) {
            version.insert(k.into(), json!(v));
        }
    }
    if let Some(l) = job["labels"].as_array() {
        let labels: Vec<&str> = l.iter().filter_map(|v| v.as_str()).collect();
        version.insert("labels".into(), json!(labels.join(",")));
        version.insert(
            "image".into(),
            json!(format!(
                "label {}: a runner label, not an image digest",
                labels.join(",")
            )),
        );
    }

    let html = s(job, "html_url").or(s(cr, "html_url"));
    let mut byproducts = vec![json!({
        "name": "check-run",
        "uri": s(cr, "html_url"),
        "annotations": {"status": cr["status"], "conclusion": cr["conclusion"]},
    })];
    if let (Some(id), true) = (cr["id"].as_u64(), x.workflow_run.is_some()) {
        byproducts.push(json!({
            "name": "log",
            "uri": format!("https://api.github.com/repos/{repo}/actions/jobs/{id}/logs"),
            "annotations": {"read": false},
        }));
    }
    for st in job["steps"].as_array().into_iter().flatten() {
        let n = st["number"].as_u64().unwrap_or(0);
        byproducts.push(json!({
            "name": format!("step {n}: {}", s(st, "name").unwrap_or("")),
            "uri": html.map(|h| format!("{h}#step:{n}:1")),
            "annotations": {
                "status": st["status"],
                "conclusion": st["conclusion"],
                "started_at": st["started_at"],
                "completed_at": st["completed_at"],
            },
        }));
    }
    let mut artifacts = 0;
    for a in x
        .artifacts
        .map(|v| &v["artifacts"])
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        artifacts += 1;
        let mut d = json!({
            "name": format!("artifact: {}", s(a, "name").unwrap_or("")),
            "uri": a["archive_download_url"],
            "annotations": {"size_in_bytes": a["size_in_bytes"], "expired": a["expired"]},
        });
        if let Some(h) = s(a, "digest").and_then(|h| h.strip_prefix("sha256:")) {
            d["digest"] = json!({"sha256": h});
        }
        byproducts.push(d);
    }

    let statement = json!({
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": c.tree_swhid(), "digest": {"gitTree": c.tree}}],
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": "https://idem.is/check",
                "externalParameters": {
                    "check": c.uri(),
                    "defined": defined,
                    "job": c.job,
                    "event": event,
                    "base_ref": pr["base"]["ref"],
                },
                "internalParameters": {
                    "run_id": wr["id"],
                    "run_attempt": job["run_attempt"].as_u64().or(wr["run_attempt"].as_u64()),
                    "job_id": cr["id"],
                    "check_suite_id": cr["check_suite"]["id"],
                },
                "resolvedDependencies": deps,
            },
            "runDetails": {
                "builder": {"id": builder_id, "version": version},
                "metadata": {
                    "invocationId": html,
                    "startedOn": s(job, "started_at").or(s(cr, "started_at")),
                    "finishedOn": s(job, "completed_at").or(s(cr, "completed_at")),
                },
                "byproducts": byproducts,
            },
        },
    });
    json!({
        "statement": statement,
        "artifacts": artifacts,
        "not_exposed": not_exposed,
        "unread": x.unread,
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

/// The answer as lines: the ids, the runs on this tree, then the runs that tested something
/// else, then the problems.
pub fn lines(v: &Value) -> Vec<String> {
    let mut out = vec![v["check"].as_str().unwrap_or("").to_string()];
    out.push(format!("tree: {}", v["tree"].as_str().unwrap_or("")));
    if let Some(w) = v["workflow"].as_str() {
        out.push(format!("workflow: {w}"));
    }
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
    use cake_core::idem::{ServedTree, WorkflowBlob};

    const TREE: &str = "2f5a0761c2f8729d2b4fd5a929d1648f5cba9ec6";
    const BLOB: &str = "bdeb624d46ce69e0da0c2d338037a749a369c74c";

    fn rec(commit: &str) -> String {
        ServedTree {
            repo: "empathic/clax".into(),
            slice: "pay".into(),
            branch: "pr/pay".into(),
            commit: commit.into(),
            tree: TREE.into(),
            base: None,
            workflows: vec![WorkflowBlob {
                file: "ci.yml".into(),
                blob: BLOB.into(),
            }],
        }
        .line()
        .unwrap()
    }

    /// A GitHub that holds, on commit `a`, a failed push run of ci.yml's bazel job and, on every
    /// other commit, a passing pull_request run of it; on each commit also a bazel job of
    /// lint.yml (suite 30) and Blacksmith's own check named bazel (suite 99).
    fn hub(a: String, stray: String) -> impl FnMut(&str) -> Result<Value> {
        move |p: &str| {
            if let Some(sha) = p.strip_prefix("/repos/empathic/clax/git/commits/") {
                let tree = if sha == stray {
                    "0".repeat(40)
                } else {
                    TREE.to_string()
                };
                return Ok(json!({"sha": sha, "tree": {"sha": tree}}));
            }
            if p == "/repos/empathic/clax/actions/jobs/1" {
                // fields as GitHub gave them for empathic/clax job 155258469153
                return Ok(json!({
                    "id": 1,
                    "run_attempt": 2,
                    "html_url": "https://github.com/empathic/clax/actions/runs/500/job/1",
                    "started_at": "2026-12-18T10:00:00Z",
                    "completed_at": "2026-12-18T10:05:00Z",
                    "runner_name": "blacksmith-16vcpu-ubuntu-2404-u6bdlecyisolelcf",
                    "runner_group_name": "blacksmith scale sets - blacksmith-16vcpu-ubuntu-2404",
                    "labels": ["blacksmith-16vcpu-ubuntu-2404"],
                    "steps": [
                        {"name": "Set up job", "number": 1, "status": "completed", "conclusion": "success"},
                        {"name": "bazel test", "number": 4, "status": "completed", "conclusion": "failure"},
                    ],
                }));
            }
            if let Some(rest) = p.strip_prefix("/repos/empathic/clax/actions/runs/") {
                assert!(rest.ends_with("/artifacts"), "{p}");
                let l = if rest == "500/artifacts" {
                    vec![json!({
                        "name": "testlogs",
                        "size_in_bytes": 10,
                        "expired": false,
                        "archive_download_url": "https://api.github.com/repos/empathic/clax/actions/artifacts/7/zip",
                        "digest": format!("sha256:{}", "e".repeat(64)),
                    })]
                } else {
                    vec![]
                };
                return Ok(json!({"total_count": l.len(), "artifacts": l}));
            }
            if p.starts_with("/repos/empathic/clax/actions/runs?head_sha=") {
                let l = vec![
                    json!({"id": 500, "run_attempt": 2, "check_suite_id": 10, "event": "push", "path": ".github/workflows/ci.yml"}),
                    json!({"id": 600, "run_attempt": 1, "check_suite_id": 20, "event": "pull_request", "path": ".github/workflows/ci.yml", "pull_requests": [{"number": 294, "base": {"ref": "main"}}]}),
                    json!({"check_suite_id": 30, "event": "push", "path": ".github/workflows/lint.yml"}),
                ];
                return Ok(json!({"total_count": 3, "workflow_runs": l}));
            }
            let sha = p.split('/').nth(5).unwrap();
            assert!(p.contains("check_name=bazel"), "{p}");
            let (conclusion, suite) = if sha == a {
                ("failure", 10)
            } else {
                ("success", 20)
            };
            let url = format!("https://github.com/x/{sha}");
            let l = vec![
                json!({
                    "id": 1,
                    "name": "bazel",
                    "head_sha": sha,
                    "status": "completed",
                    "conclusion": conclusion,
                    "check_suite": {"id": suite},
                    "app": {"slug": "github-actions"},
                    "html_url": url,
                }),
                json!({"id": 4, "name": "bazel", "head_sha": sha, "conclusion": "success", "check_suite": {"id": 30}, "app": {"slug": "github-actions"}}),
                json!({"id": 3, "name": "bazel", "head_sha": sha, "conclusion": "success", "check_suite": {"id": 99}, "app": {"slug": "blacksmith"}}),
                // another check whose name starts the same is not this one
                json!({"id": 2, "name": "bazel-lint", "head_sha": sha}),
            ];
            Ok(json!({"total_count": l.len(), "check_runs": l}))
        }
    }

    #[test]
    fn a_workflow_check_counts_its_own_push_runs_and_lists_pull_request_runs_apart() {
        let (a, b, stray) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let served = [rec(&a), rec(&b), rec(&stray)].concat();
        let ci = Defined::workflow("ci.yml").unwrap();
        let c = CheckOnTree::new("empathic/clax", ci, "bazel", TREE).unwrap();
        let mut asked: Vec<String> = vec![];
        let mut inner = hub(a.clone(), stray.clone());
        let mut get = |p: &str| -> Result<Value> {
            asked.push(p.to_string());
            inner(p)
        };
        let v = resolve(&mut get, &served, &c);
        assert_eq!(
            v["check"],
            "https://idem.is/check/empathic/clax/ci.yml/bazel/swh:1:dir:2f5a0761c2f8729d2b4fd5a929d1648f5cba9ec6"
        );
        assert_eq!(
            v["workflow"],
            "swh:1:cnt:bdeb624d46ce69e0da0c2d338037a749a369c74c;origin=https://github.com/empathic/clax;path=/.github/workflows/ci.yml"
        );
        // lint.yml's bazel job and Blacksmith's bazel check are other checks: not listed at all
        let runs = v["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1, "{v}");
        assert_eq!(runs[0]["conclusion"], "failure");
        assert_eq!(runs[0]["event"], "push");
        assert_eq!(runs[0]["commit"], a.as_str());
        let other = v["not_on_this_tree"].as_array().unwrap();
        assert_eq!(other.len(), 1, "{v}");
        assert_eq!(other[0]["event"], "pull_request");
        assert_eq!(other[0]["commit"], b.as_str());
        assert_eq!(v["problems"][0]["commit"], stray.as_str());
        // the stray commit's runs were never asked for
        assert!(
            !asked
                .iter()
                .any(|p| p.contains(&format!("{stray}/check-runs")))
        );
        let text = lines(&v);
        assert!(
            text[2].starts_with("workflow: swh:1:cnt:bdeb624d"),
            "{text:?}"
        );
        assert!(
            text[3].starts_with("failure: run 1 by github-actions (push)"),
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
    fn an_app_check_is_listed_never_counted_and_reads_no_workflow_runs() {
        let (a, stray) = ("a".repeat(40), "c".repeat(40));
        let app = Defined::app("blacksmith").unwrap();
        let c = CheckOnTree::new("empathic/clax", app, "bazel", TREE).unwrap();
        let mut asked: Vec<String> = vec![];
        let mut inner = hub(a.clone(), stray);
        let mut get = |p: &str| -> Result<Value> {
            asked.push(p.to_string());
            inner(p)
        };
        let v = resolve(&mut get, &rec(&a), &c);
        assert!(v["runs"].as_array().unwrap().is_empty(), "{v}");
        let other = v["not_on_this_tree"].as_array().unwrap();
        assert_eq!(other.len(), 1, "{v}");
        assert_eq!(other[0]["id"], 3);
        assert!(v["workflow"].is_null());
        assert!(!asked.iter().any(|p| p.contains("/actions/")));
        let st = &other[0]["provenance"]["statement"];
        assert_eq!(
            st["predicate"]["runDetails"]["builder"]["id"],
            "https://github.com/apps/blacksmith"
        );
        assert_eq!(
            st["predicate"]["buildDefinition"]["externalParameters"]["defined"]["app"],
            "blacksmith"
        );
    }

    #[test]
    fn each_run_is_slsa_provenance_whose_subject_is_the_tree() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let mut based = served_with_tree(&rec(&a), "empathic/clax", TREE).remove(0);
        based.base = Some("f".repeat(40));
        let served = [based.line().unwrap(), rec(&b)].concat();
        let ci = Defined::workflow("ci.yml").unwrap();
        let c = CheckOnTree::new("empathic/clax", ci, "bazel", TREE).unwrap();
        let v = resolve(&mut hub(a.clone(), "c".repeat(40)), &served, &c);
        let p = &v["runs"][0]["provenance"];
        let st = &p["statement"];
        assert_eq!(st["_type"], "https://in-toto.io/Statement/v1");
        assert_eq!(st["predicateType"], "https://slsa.dev/provenance/v1");
        assert_eq!(st["subject"][0]["name"], format!("swh:1:dir:{TREE}"));
        assert_eq!(st["subject"][0]["digest"]["gitTree"], TREE);
        let bd = &st["predicate"]["buildDefinition"];
        let ep = &bd["externalParameters"];
        assert_eq!(ep["defined"]["path"], ".github/workflows/ci.yml");
        assert!(
            ep["defined"]["swhid"]
                .as_str()
                .unwrap()
                .starts_with(&format!("swh:1:cnt:{BLOB};"))
        );
        assert_eq!(ep["job"], "bazel");
        assert_eq!(ep["event"], "push");
        assert_eq!(bd["internalParameters"]["run_id"], 500);
        assert_eq!(bd["internalParameters"]["run_attempt"], 2);
        let deps = bd["resolvedDependencies"].as_array().unwrap();
        assert_eq!(deps[0]["digest"]["gitTree"], TREE);
        assert_eq!(deps[1]["digest"]["gitCommit"], a.as_str());
        assert_eq!(deps[2]["name"], "base");
        assert_eq!(deps[2]["digest"]["gitCommit"], "f".repeat(40));
        let rd = &st["predicate"]["runDetails"];
        assert_eq!(
            rd["builder"]["id"],
            "https://idem.is/runner/empathic/clax/blacksmith%20scale%20sets%20-%20blacksmith-16vcpu-ubuntu-2404/blacksmith-16vcpu-ubuntu-2404"
        );
        assert!(
            rd["builder"]["version"]["image"]
                .as_str()
                .unwrap()
                .contains("not an image digest")
        );
        assert_eq!(rd["metadata"]["startedOn"], "2026-12-18T10:00:00Z");
        assert_eq!(
            rd["metadata"]["invocationId"],
            "https://github.com/empathic/clax/actions/runs/500/job/1"
        );
        let by = rd["byproducts"].as_array().unwrap();
        assert!(by.iter().any(|b| b["name"] == "step 4: bazel test"
            && b["annotations"]["conclusion"] == "failure"
            && b["uri"] == "https://github.com/empathic/clax/actions/runs/500/job/1#step:4:1"));
        assert!(
            by.iter()
                .any(|b| b["name"] == "artifact: testlogs"
                    && b["digest"]["sha256"] == "e".repeat(64))
        );
        assert!(
            p["not_exposed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().starts_with("exit code"))
        );
        assert!(p["unread"].as_array().unwrap().is_empty());
        // the pull_request run names the merge it tested and says it is not recorded
        let o = &v["not_on_this_tree"][0]["provenance"];
        let deps = o["statement"]["predicate"]["buildDefinition"]["resolvedDependencies"]
            .as_array()
            .unwrap();
        assert!(deps.iter().any(|d| d["name"] == "merge"
            && d["uri"] == "git+https://github.com/empathic/clax@refs/pull/294/merge"
            && d["annotations"]["recorded"] == false));
        assert_eq!(
            o["statement"]["predicate"]["buildDefinition"]["externalParameters"]["base_ref"],
            "main"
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
        let ci = Defined::workflow("ci.yml").unwrap();
        let c = CheckOnTree::new("empathic/clax", ci, "bazel", &"d".repeat(40)).unwrap();
        let mut get = |p: &str| -> Result<Value> { panic!("read {p}") };
        let v = resolve(&mut get, &rec(&"a".repeat(40)), &c);
        assert!(lines(&v)[2].starts_with("cake served no commit with this tree"));
    }
}
