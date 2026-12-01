//! `cake fetch` and `cake status`: the reads, against a fakehub's shapes.

use cake_core::cut::Cut;
use cake_gh::FromGithub as _;
use cake_gh::read::{fetch, render, review_decision, status};
use cake_gh::{Fake, Pr, Stack, head_of, plan_pr, wants};
use serde_json::{Value, json};

fn chain(ids: &[&str]) -> Cut {
    let mut t = "[meta]\nbase='main'\n".to_string();
    for id in ids {
        t += &format!("[[slice]]\nid='{id}'\ntitle='{id}'\ntake=['{id}']\n");
    }
    Cut::parse(&(t + "[fridge]\ntake=[]\n")).unwrap()
}

fn served(ids: &[&str]) -> (Fake, Cut) {
    let cut = chain(ids);
    let mut f = Fake::default();
    f.run(&plan_pr(&cut, "o/r").unwrap()).unwrap();
    (f, cut)
}

fn heads(cut: &Cut) -> Vec<String> {
    cut.slices.iter().map(|s| head_of(cut, &s.id)).collect()
}

fn getter(f: &mut Fake) -> impl FnMut(&str) -> anyhow::Result<Value> + '_ {
    |p| {
        let (st, v) = f.handle("GET", p, Value::Null)?;
        anyhow::ensure!(st < 300, "GET {p} -> {st}: {v}");
        Ok(v)
    }
}

#[test]
fn fetch_reads_exactly_the_plans_prs_and_their_stack_as_the_files_ice_and_serve_read() {
    let (mut f, cut) = served(&["a", "b", "c"]);
    // a PR that is not the plan's: it is not read
    f.handle(
        "POST",
        "/repos/o/r/pulls",
        json!({ "head": "elsewhere", "base": "main", "title": "x" }),
    )
    .unwrap();
    let (open, stacks) = fetch(&mut getter(&mut f), "o/r", &heads(&cut)).unwrap();
    assert_eq!(open.len(), 3);
    let prs: Vec<Pr> = open.iter().map(|p| Pr::from_github(p).unwrap()).collect();
    assert_eq!(
        prs.iter().map(|p| p.head.clone()).collect::<Vec<_>>(),
        heads(&cut)
    );
    // the stack once, though three of its PRs were asked about
    assert_eq!(stacks.len(), 1);
    assert_eq!(Stack::from_github(&stacks[0]).unwrap().changes.len(), 3);
    // what `serve pr --update --open` makes of it: the served plan is unchanged
    let u = cake_gh::plan_update_with(&wants(&cut).unwrap(), "o/r", &prs, &[]).unwrap();
    assert!(
        u.differences.iter().all(|d| !d.to_string().contains("body")),
        "{:?}",
        u.differences
    );
}

#[test]
fn fetch_of_an_unserved_plan_is_empty() {
    let cut = chain(&["a", "b"]);
    let mut f = Fake::default();
    let (open, stacks) = fetch(&mut getter(&mut f), "o/r", &heads(&cut)).unwrap();
    assert!(open.is_empty() && stacks.is_empty());
}

#[test]
fn status_names_state_mergeability_checks_and_reviews_per_slice() {
    let (mut f, cut) = served(&["a", "b", "c"]);
    let prs = f.prs().to_vec();
    // a: green, required check ran; b: required check failed, conflicting, changes requested;
    // c: nothing ran yet, but `test` is required of its base
    f.set_required("main", &["test"]);
    f.set_required(&prs[0].head, &["test"]);
    f.set_required(&prs[1].head, &["test"]);
    f.set_checks(
        &prs[0].head_sha,
        &[
            ("test", "completed", Some("success")),
            ("lint", "completed", Some("success")),
        ],
    );
    f.set_checks(&prs[1].head_sha, &[("test", "completed", Some("failure"))]);
    f.set_mergeable(prs[1].number, Some(false), "dirty");
    f.set_reviews(
        prs[0].number,
        &[("bobby", "COMMENTED"), ("bobby", "APPROVED")],
    );
    f.set_reviews(prs[1].number, &[("bobby", "CHANGES_REQUESTED")]);
    let slices: Vec<(String, String)> = cut
        .slices
        .iter()
        .map(|s| (s.id.clone(), head_of(&cut, &s.id)))
        .collect();
    let get = &mut getter(&mut f);
    let (open, _) = fetch(get, "o/r", &heads(&cut)).unwrap();
    let open: Vec<Pr> = open.iter().map(|p| Pr::from_github(p).unwrap()).collect();
    let rows = status(get, "o/r", &slices, &open).unwrap();

    assert_eq!(rows.len(), 3);
    let a = &rows[0];
    assert_eq!(a.pr, Some(prs[0].number));
    assert_eq!((a.state.as_str(), a.draft), ("open", false));
    assert_eq!((a.mergeable, a.merge_state.as_str()), (Some(true), "clean"));
    assert_eq!(a.review_decision, "APPROVED");
    let named: Vec<(&str, &str, bool)> = a
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.conclusion.as_str(), c.required))
        .collect();
    assert_eq!(
        named,
        vec![("lint", "success", false), ("test", "success", true)]
    );

    let b = &rows[1];
    assert_eq!((b.mergeable, b.merge_state.as_str()), (Some(false), "dirty"));
    assert_eq!(b.review_decision, "CHANGES_REQUESTED");
    assert_eq!(b.checks[0].conclusion, "failure");
    assert!(b.checks[0].required);

    // c: the required check has not run: reported, not hidden
    let c = &rows[2];
    assert_eq!(c.review_decision, "NONE");
    assert_eq!(
        (c.checks[0].name.as_str(), c.checks[0].status.as_str()),
        ("test", "missing")
    );

    // the text names each slice's PR and each check
    let text = render(&rows);
    assert!(text.contains(&format!("a: #{} open mergeable (clean) review APPROVED", a.pr.unwrap())));
    assert!(text.contains("    test (required): failure"));
    assert!(text.contains("conflicting (dirty)"));
}

#[test]
fn a_required_check_that_never_ran_is_missing_and_a_slice_without_a_pr_says_so() {
    let (mut f, _) = served(&["a"]);
    let prs = f.prs().to_vec();
    f.set_required("main", &["test", "nix"]);
    f.set_checks(&prs[0].head_sha, &[("test", "in_progress", None)]);
    // the plan has a second slice that was never served
    let cut = chain(&["a", "z"]);
    let slices: Vec<(String, String)> = cut
        .slices
        .iter()
        .map(|s| (s.id.clone(), head_of(&cut, &s.id)))
        .collect();
    let get = &mut getter(&mut f);
    let (open, _) = fetch(get, "o/r", &heads(&cut)).unwrap();
    let open: Vec<Pr> = open.iter().map(|p| Pr::from_github(p).unwrap()).collect();
    let rows = status(get, "o/r", &slices, &open).unwrap();
    let a = &rows[0];
    let got: Vec<(&str, &str, bool)> = a
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status.as_str(), c.required))
        .collect();
    assert_eq!(
        got,
        vec![("test", "in_progress", true), ("nix", "missing", true)]
    );
    let z = &rows[1];
    assert_eq!((z.pr, z.state.as_str()), (None, "none"));
    assert!(render(&rows).contains("z: no open PR"));
}

#[test]
fn review_decision_follows_each_reviewers_latest_decisive_review() {
    let r = |v: Value, req| review_decision(&v, req);
    assert_eq!(r(json!([]), 0), "NONE");
    assert_eq!(r(json!([]), 1), "REVIEW_REQUIRED");
    let rev = |u: &str, s: &str| json!({ "user": { "login": u }, "state": s });
    // a later approval from the same reviewer clears their earlier change request
    assert_eq!(
        r(json!([rev("x", "CHANGES_REQUESTED"), rev("x", "APPROVED")]), 0),
        "APPROVED"
    );
    // another reviewer's standing request still blocks
    assert_eq!(
        r(json!([rev("x", "APPROVED"), rev("y", "CHANGES_REQUESTED")]), 0),
        "CHANGES_REQUESTED"
    );
    // a comment decides nothing
    assert_eq!(r(json!([rev("x", "COMMENTED")]), 0), "NONE");
}

#[test]
fn lists_longer_than_a_page_are_read_whole() {
    let (mut f, cut) = served(&["a"]);
    let pr = f.prs()[0].clone();
    // 130 check runs: the required one is the last; 105 reviews: the change request is the last
    let names: Vec<String> = (0..129).map(|i| format!("job{i:03}")).collect();
    let mut runs: Vec<(&str, &str, Option<&str>)> = names
        .iter()
        .map(|n| (n.as_str(), "completed", Some("success")))
        .collect();
    runs.push(("test", "completed", Some("failure")));
    f.set_checks(&pr.head_sha, &runs);
    f.set_required("main", &["test"]);
    let users: Vec<String> = (0..104).map(|i| format!("u{i}")).collect();
    let mut reviews: Vec<(&str, &str)> = users.iter().map(|u| (u.as_str(), "APPROVED")).collect();
    reviews.push(("last", "CHANGES_REQUESTED"));
    f.set_reviews(pr.number, &reviews);
    let slices = vec![("a".to_string(), head_of(&cut, "a"))];
    let get = &mut getter(&mut f);
    let (open, _) = fetch(get, "o/r", &heads(&cut)).unwrap();
    let open: Vec<Pr> = open.iter().map(|p| Pr::from_github(p).unwrap()).collect();
    let rows = status(get, "o/r", &slices, &open).unwrap();
    let t = rows[0].checks.iter().find(|c| c.name == "test").unwrap();
    assert_eq!((t.conclusion.as_str(), t.required), ("failure", true));
    assert_eq!(rows[0].checks.len(), 130);
    assert_eq!(rows[0].review_decision, "CHANGES_REQUESTED");
}

#[test]
fn enc_makes_a_branch_one_path_segment() {
    assert_eq!(cake_gh::read::enc("wip/x y#1"), "wip%2Fx%20y%231");
    assert_eq!(cake_gh::read::enc("a-b_c.d~e"), "a-b_c.d~e");
}
