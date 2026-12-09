//! `cake land`: the longest ready run from the bottom lands one PR at a time from the bottom, each
//! with one squash merge-async.

mod common;

use cake_core::cut::Cut;
use cake_gh::land::{Checks, plan_land};
use cake_gh::{Fake, Pr, plan_pr, wants};
use common::golden;
use serde_json::{Value, json};

fn chain(ids: &[&str]) -> Cut {
    let mut t = "[meta]\nbase='main'\n".to_string();
    for id in ids {
        t += &format!("[[slice]]\nid='{id}'\ntitle='{id}'\ntake=['{id}']\n");
    }
    Cut::parse(&(t + "[fridge]\ntake=[]\n")).unwrap()
}

fn open(f: &mut Fake) -> Vec<Pr> {
    let (_, v) = f
        .handle("GET", "/repos/o/r/pulls?state=open", Value::Null)
        .unwrap();
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| Pr::from_github(p).unwrap())
        .collect()
}

fn checks(f: &mut Fake, sha: &str) -> anyhow::Result<Checks> {
    let (_, v) = f
        .handle(
            "GET",
            &format!("/repos/o/r/commits/{sha}/check-runs"),
            Value::Null,
        )
        .unwrap();
    Checks::from_github(&v)
}

#[test]
fn a_recorded_green_check_run_list_is_green() {
    assert_eq!(
        Checks::from_github(&golden("github/cake/check-runs-74690c0.json")).unwrap(),
        Checks::Green
    );
}

#[test]
fn the_ready_run_from_the_bottom_lands_with_one_request_on_its_top() {
    let c = chain(&["a", "b", "c"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let prs = open(&mut f);
    let sha = |n: u64| prs.iter().find(|p| p.number == n).unwrap().head_sha.clone();
    // a and b green; c's checks still running
    f.set_checks(&sha(1), &[("test", "completed", Some("success"))]);
    f.set_checks(
        &sha(2),
        &[
            ("test", "completed", Some("success")),
            ("lint", "completed", Some("skipped")),
        ],
    );
    f.set_checks(&sha(3), &[("test", "in_progress", None)]);
    let ws = wants(&c).unwrap();
    // nothing pinned yet: nothing lands
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| false, &mut |s| {
        checks(&mut f, s)
    })
    .unwrap();
    assert!(l.request.is_none());
    assert_eq!(l.steps[0].why, "not pinned (still planning)");
    // all pinned: a and b are the ready run; it lands one PR at a time from the bottom (each a
    // signed squash), a first with a's head as checked; c waits
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
        checks(&mut f, s)
    })
    .unwrap();
    let ready: Vec<bool> = l.steps.iter().map(|s| s.ready).collect();
    assert_eq!(ready, [true, true, false]);
    assert_eq!(l.steps[2].why, "checks are still running");
    let req = l.request.unwrap();
    assert_eq!(req.path, "/repos/o/r/pulls/1/merge-async");
    assert_eq!(req.body, json!({"merge_method": "squash", "sha": sha(1)}));
    common::conforms(&common::spec(), &req).unwrap();
    let send = |f: &mut Fake, req: &cake_gh::Request| {
        let (st, v) = f.handle(&req.method, &req.path, req.body.clone()).unwrap();
        assert_eq!(st, 202);
        let uuid = v["details"]["uuid"].as_str().unwrap().to_string();
        let (_, r) = f
            .handle("GET", &format!("{}/{uuid}", req.path), Value::Null)
            .unwrap();
        assert_eq!(r["status"], "merged");
    };
    send(&mut f, &req);
    // the next call starts above a: b, retargeted onto main
    let open_now = open(&mut f);
    let l = cake_gh::land::plan_land_after(
        &ws,
        "o/r",
        &open_now,
        "main",
        &|_| true,
        &mut |s| checks(&mut f, s),
        &["a".into()],
    )
    .unwrap();
    let req = l.request.unwrap();
    assert_eq!(req.path, "/repos/o/r/pulls/2/merge-async");
    send(&mut f, &req);
    let left: Vec<u64> = open(&mut f).iter().map(|p| p.number).collect();
    assert_eq!(left, [3]);
}

#[test]
fn a_failed_check_a_draft_or_a_push_after_the_check_does_not_land() {
    let c = chain(&["a", "b"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let prs = open(&mut f);
    let ws = wants(&c).unwrap();
    f.set_checks(&prs[0].head_sha, &[("test", "completed", Some("failure"))]);
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
        checks(&mut f, s)
    })
    .unwrap();
    assert!(l.request.is_none());
    assert_eq!(l.steps[0].why, "checks failed: test (failure)");
    assert_eq!(l.steps[1].why, "waits for the slice below it");
    // green, but a push lands after the check: GitHub refuses the stale sha
    f.set_checks(&prs[0].head_sha, &[("test", "completed", Some("success"))]);
    let l = plan_land(&ws, "o/r", &prs, "main", &|s| s == "a", &mut |s| {
        checks(&mut f, s)
    })
    .unwrap();
    let req = l.request.unwrap();
    f.push_head(1, &"9".repeat(40));
    let (_, v) = f.handle(&req.method, &req.path, req.body.clone()).unwrap();
    let uuid = v["details"]["uuid"].as_str().unwrap();
    let (_, r) = f
        .handle("GET", &format!("{}/{uuid}", req.path), Value::Null)
        .unwrap();
    assert_eq!(r["status"], "failed");
    assert_eq!(open(&mut f).len(), 2, "nothing merged");
    // no checks at all is not green
    assert_eq!(checks(&mut f, &"8".repeat(40)).unwrap(), Checks::None);
}

#[test]
fn an_accepted_failure_lands_past_exactly_that_check_with_the_rules_bypassed() {
    let c = chain(&["a", "b"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let prs = open(&mut f);
    let ws = wants(&c).unwrap();
    let accepting = |f: &mut Fake, sha: &str| {
        let (_, v) = f
            .handle(
                "GET",
                &format!("/repos/o/r/commits/{sha}/check-runs"),
                Value::Null,
            )
            .unwrap();
        Checks::from_github_accepting(&v, Some("ci-definition"))
    };
    // ci-definition failed, the rest still running: wait
    f.set_checks(
        &prs[0].head_sha,
        &[
            ("ci-definition", "completed", Some("failure")),
            ("route", "queued", None),
        ],
    );
    f.set_checks(
        &prs[1].head_sha,
        &[
            ("ci-definition", "completed", Some("failure")),
            ("route", "completed", Some("success")),
        ],
    );
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
        accepting(&mut f, s)
    })
    .unwrap();
    assert_eq!(l.steps[0].why, "checks are still running");
    assert!(l.request.is_none());
    // another check failed too: not accepted
    f.set_checks(
        &prs[0].head_sha,
        &[
            ("ci-definition", "completed", Some("failure")),
            ("route", "completed", Some("failure")),
        ],
    );
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
        accepting(&mut f, s)
    })
    .unwrap();
    assert_eq!(
        l.steps[0].why,
        "checks failed: ci-definition (failure), route (failure)"
    );
    // only ci-definition failed, everything else green: lands, with the rules bypassed on the record
    f.set_checks(
        &prs[0].head_sha,
        &[
            ("ci-definition", "completed", Some("failure")),
            ("route", "completed", Some("success")),
        ],
    );
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
        accepting(&mut f, s)
    })
    .unwrap();
    assert!(l.steps.iter().all(|s| s.ready), "{:?}", l.steps);
    assert!(
        l.steps[0]
            .why
            .contains("every check green but ci-definition")
    );
    let req = l.request.unwrap();
    assert_eq!(req.body["bypass_rules"], true);
    common::conforms(&common::spec(), &req).unwrap();
    // past a failed check the rules are bypassed, and GitHub allows that only for the bottom-most
    // unmerged PR of a stack: the run lands one PR at a time, bottom first
    assert_eq!(req.path, "/repos/o/r/pulls/1/merge-async");
    let mut top = req.clone();
    top.path = "/repos/o/r/pulls/2/merge-async".into();
    top.body["sha"] = json!(prs[1].head_sha);
    let (st, v) = f.handle(&top.method, &top.path, top.body.clone()).unwrap();
    assert_eq!(st, 400, "{v}");
    assert!(
        v["details"]["message"]
            .as_str()
            .unwrap()
            .contains("bottom-most")
    );
    let (st, _) = f.handle(&req.method, &req.path, req.body.clone()).unwrap();
    assert_eq!(st, 202);
    // the next run starts above what this one landed
    let open_now = open(&mut f);
    let l = cake_gh::land::plan_land_after(
        &ws,
        "o/r",
        &open_now,
        "main",
        &|_| true,
        &mut |s| accepting(&mut f, s),
        &["a".into()],
    )
    .unwrap();
    assert_eq!(l.steps.len(), 1, "{:?}", l.steps);
    assert_eq!(
        l.request.unwrap().path,
        "/repos/o/r/pulls/2/merge-async",
        "b, now on main"
    );
    // without accepting, the same checks do not land
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
        checks(&mut f, s)
    })
    .unwrap();
    assert!(l.request.is_none());
}

/// A head whose CI was turned off (a path filter, an `if:`) reports only skipped or neutral runs.
/// Those do not fail it, and they do not prove it: it waits like a head with no runs at all.
#[test]
fn skipped_and_neutral_runs_alone_do_not_make_a_head_green() {
    let c = chain(&["a"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let prs = open(&mut f);
    let sha = prs[0].head_sha.clone();
    let ws = wants(&c).unwrap();
    for runs in [
        vec![("Proof", "completed", Some("skipped"))],
        vec![
            ("Proof", "completed", Some("skipped")),
            ("lint", "completed", Some("neutral")),
        ],
    ] {
        f.set_checks(&sha, &runs);
        assert_eq!(checks(&mut f, &sha).unwrap(), Checks::None, "{runs:?}");
        let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
            checks(&mut f, s)
        })
        .unwrap();
        assert!(!l.steps[0].ready, "{:?}", l.steps);
        assert!(l.steps[0].why.contains("no check succeeded"), "{:?}", l.steps);
        assert!(l.request.is_none(), "{runs:?} must not land");
    }
    // one success beside them: green, as before
    f.set_checks(
        &sha,
        &[
            ("Proof", "completed", Some("skipped")),
            ("test", "completed", Some("success")),
        ],
    );
    assert_eq!(checks(&mut f, &sha).unwrap(), Checks::Green);
}

/// `--accept-failed` lands past one failed check when everything else is green. With nothing
/// else, or everything else skipped, nothing proved the head: the bypass is not earned.
#[test]
fn an_accepted_failure_needs_another_check_that_succeeded() {
    let c = chain(&["a"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let prs = open(&mut f);
    let sha = prs[0].head_sha.clone();
    let ws = wants(&c).unwrap();
    for runs in [
        vec![("ci-definition", "completed", Some("failure"))],
        vec![
            ("ci-definition", "completed", Some("failure")),
            ("route", "completed", Some("skipped")),
        ],
    ] {
        f.set_checks(&sha, &runs);
        let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| {
            let (_, v) = f
                .handle(
                    "GET",
                    &format!("/repos/o/r/commits/{s}/check-runs"),
                    Value::Null,
                )
                .unwrap();
            Checks::from_github_accepting(&v, Some("ci-definition"))
        })
        .unwrap();
        assert!(!l.steps[0].ready, "{runs:?}: {:?}", l.steps);
        assert!(l.request.is_none(), "{runs:?} must not land with the rules bypassed");
    }
}

/// A required check that has not started is not among a head's check runs, so the runs alone
/// read green. Held to what the trunk requires, the head waits (issue #70).
#[test]
fn a_required_check_with_no_run_holds_a_head_that_reads_green() {
    let c = chain(&["a"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    f.set_required("main", &["test", "Claude Approvals"]);
    let prs = open(&mut f);
    let sha = prs[0].head_sha.clone();
    let ws = wants(&c).unwrap();
    let (_, rules) = f
        .handle("GET", "/repos/o/r/rules/branches/main", Value::Null)
        .unwrap();
    let required = cake_gh::read::required_checks(&rules);
    assert_eq!(required, ["Claude Approvals", "test"]);
    let mut held = |f: &mut Fake, sha: &str| {
        let (_, v) = f
            .handle(
                "GET",
                &format!("/repos/o/r/commits/{sha}/check-runs"),
                Value::Null,
            )
            .unwrap();
        Checks::from_github(&v)?.requiring(&v, &required)
    };
    f.set_checks(&sha, &[("test", "completed", Some("success"))]);
    assert_eq!(checks(&mut f, &sha).unwrap(), Checks::Green, "the runs alone");
    assert_eq!(
        held(&mut f, &sha).unwrap(),
        Checks::Missing(vec!["Claude Approvals".into()])
    );
    let l = plan_land(&ws, "o/r", &prs, "main", &|_| true, &mut |s| held(&mut f, s)).unwrap();
    assert_eq!(
        l.steps[0].why,
        "a required check has not reported on its head: Claude Approvals"
    );
    assert!(l.request.is_none());
    // once it reports, the head is what its runs say
    f.set_checks(
        &sha,
        &[
            ("test", "completed", Some("success")),
            ("Claude Approvals", "completed", Some("success")),
        ],
    );
    assert_eq!(held(&mut f, &sha).unwrap(), Checks::Green);
    // a head that is not landable anyway keeps its own reason
    f.set_checks(&sha, &[("test", "completed", Some("failure"))]);
    assert!(matches!(held(&mut f, &sha).unwrap(), Checks::Failed(_)));
}

#[test]
fn only_the_latest_run_of_each_check_counts() {
    // recorded: bdelanghe/cake #35's head had a `test` run cancelled by the newer run of the same
    // workflow (the PR was reopened while it ran) and a `test` run that passed
    let v = golden("github/cake/check-runs-35-superseded.json");
    assert_eq!(v["check_runs"].as_array().unwrap().len(), 2);
    let names: Vec<String> = cake_gh::land::runs(&v)
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    let mut sorted = names.clone();
    sorted.dedup();
    assert_eq!(names.len(), sorted.len(), "one run per name: {names:?}");
    let test = cake_gh::land::runs(&v)
        .unwrap()
        .into_iter()
        .find(|r| r.name == "test")
        .unwrap();
    assert_eq!(test.conclusion, "success");
    assert_eq!(Checks::from_github(&v).unwrap(), Checks::Green);
    // the fake: a cancelled run, then its re-run that passed: green
    let c = chain(&["a"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let prs = open(&mut f);
    f.set_checks(
        &prs[0].head_sha,
        &[
            ("enable", "completed", Some("cancelled")),
            ("enable", "completed", Some("success")),
        ],
    );
    assert_eq!(checks(&mut f, &prs[0].head_sha).unwrap(), Checks::Green);
    // and the other way round: a later failure is a failure
    f.set_checks(
        &prs[0].head_sha,
        &[
            ("enable", "completed", Some("success")),
            ("enable", "completed", Some("failure")),
        ],
    );
    assert_eq!(
        checks(&mut f, &prs[0].head_sha).unwrap(),
        Checks::Failed(vec!["enable (failure)".into()])
    );
}

/// A head with more check runs than one page holds: the failing run on page 2 is read, so the
/// head is not green.
#[test]
fn a_failure_past_the_first_page_of_check_runs_is_not_green() {
    let c = chain(&["a"]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let sha = open(&mut f)[0].head_sha.clone();
    let names: Vec<String> = (0..120).map(|i| format!("check-{i:03}")).collect();
    let mut runs: Vec<(&str, &str, Option<&str>)> = names
        .iter()
        .map(|n| (n.as_str(), "completed", Some("success")))
        .collect();
    runs.push(("zz-last", "completed", Some("failure")));
    f.set_checks(&sha, &runs);
    let v = cake_gh::land::check_runs(
        &mut |p: &str| f.handle("GET", p, Value::Null).map(|(_, v)| v),
        &format!("/repos/o/r/commits/{sha}/check-runs"),
    )
    .unwrap();
    assert_eq!(v["check_runs"].as_array().unwrap().len(), 121);
    assert_eq!(
        Checks::from_github(&v).unwrap(),
        Checks::Failed(vec!["zz-last (failure)".into()])
    );
}

/// A read that comes back shorter than GitHub's total_count fails closed.
#[test]
fn a_short_check_runs_read_is_an_error() {
    let one = json!({"id": 1, "head_sha": "s", "node_id": "", "external_id": null, "url": "", "html_url": null, "details_url": null,
        "status": "completed", "conclusion": "success", "started_at": null, "completed_at": null,
        "output": { "title": null, "summary": null, "text": null, "annotations_count": 0, "annotations_url": "" },
        "name": "test", "check_suite": null, "app": null, "pull_requests": []});
    let r = cake_gh::land::check_runs(
        &mut |_: &str| Ok(json!({"total_count": 2, "check_runs": [one.clone()]})),
        "/repos/o/r/commits/s/check-runs",
    );
    assert!(r.is_err(), "{r:?}");
}
