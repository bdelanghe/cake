//! Recorded real GitHub replies deserialize into the generated wire types.

mod common;

use cake_gh::generated::{
    PullRequest, PullRequestSimple, PullRequestStack, PullRequestStackMinimal, Stack,
};
use common::golden;

#[test]
fn recorded_pull_requests_and_stacks_deserialize_into_the_generated_types() {
    let mut n = 0;
    for e in std::fs::read_dir(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/github/toolpath"),
    )
    .unwrap()
    {
        let name = e.unwrap().file_name().into_string().unwrap();
        if name.starts_with("pulls-head-") {
            let v = golden(&format!("github/toolpath/{name}"));
            let prs: Vec<PullRequestSimple> =
                serde_json::from_value(v).unwrap_or_else(|err| panic!("{name}: {err}"));
            n += prs.len();
        }
    }
    assert_eq!(n, 12, "the open stack #359..#370");
    let stacks: Vec<PullRequestStackMinimal> =
        serde_json::from_value(golden("github/toolpath/stacks.json")).unwrap();
    assert_eq!(stacks.len(), 19);
    for f in ["pulls-create-2", "pulls-create-3"] {
        let pr: PullRequest = serde_json::from_value(golden(&format!("github/cake/{f}.json")))
            .unwrap_or_else(|err| panic!("{f}: {err}"));
        assert!(pr.number == 2 || pr.number == 3);
    }
    let st: Stack = serde_json::from_value(golden("github/cake/stacks-create-4.json")).unwrap();
    assert_eq!(st.number, 4);
    // a PR's own `stack` field is the description's short pull-request-stack
    let pr: PullRequest =
        serde_json::from_value(golden("github/cake/pulls-3-stacked.json")).unwrap();
    let short: &PullRequestStack = pr.stack.as_ref().unwrap();
    assert_eq!((short.position, short.size), (Some(2), Some(2)));
}

/// A label made without a description comes back with `description: null` (the description says a
/// required string): the reply to the eat job's PR #134, which `cake watch` could not read.
#[test]
fn a_pull_request_whose_label_has_no_description_is_read() {
    let v = golden("github/cake/pulls-134-label.json");
    let pr = cake_gh::Pr::from_github(&v).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((pr.number, pr.labels.as_slice()), (134, &["cake".to_string()][..]));
}

/// Every request body cake builds is a value of the generated request type for its operation.
#[test]
fn every_request_body_cake_builds_is_a_generated_request_type() {
    use cake_gh::generated as g;
    let mut c = cake_core::cut::Cut::parse(
        "[meta]\nbase='main'\n[[slice]]\nid='a'\ntitle='a'\ntake=['a']\n[[slice]]\nid='b'\ntitle='b'\nbody='x'\nassignees=['me']\nreviewers=['you']\nlabels=['cake']\ntake=['b']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    // people are held back until a PR's checks pass; these bodies must be built, so release them
    let held_free = |c: &cake_core::cut::Cut| {
        let mut w = cake_gh::wants(c).unwrap();
        w.list.iter_mut().for_each(|x| x.defer_people = false);
        w
    };
    let mut reqs = cake_gh::plan_pr_with(&held_free(&c), "o/r").unwrap();
    // and the update requests: a PR that drifted on every field
    let mut f = cake_gh::Fake::default();
    f.run(&reqs).unwrap();
    c.slices[1].reviewers = Some(vec![]);
    c.slices[1].assignees = Some(vec![]);
    c.slices[1].title = "b2".into();
    let (_, open) = f
        .handle(
            "GET",
            "/repos/o/r/pulls?state=open",
            serde_json::Value::Null,
        )
        .unwrap();
    let open: Vec<cake_gh::Pr> = open
        .as_array()
        .unwrap()
        .iter()
        .map(|v| cake_gh::Pr::from_github(v).unwrap())
        .collect();
    reqs.extend(
        cake_gh::plan_update_with(&held_free(&c), "o/r", &open, &[])
            .unwrap()
            .requests,
    );
    let mut seen = 0;
    for r in &reqs {
        let mut b = r.body.clone();
        cake_gh::substitute(&mut b, &[("a".into(), 1), ("b".into(), 2)]).unwrap();
        let ok = match (r.method.as_str(), r.path.rsplit('/').next().unwrap()) {
            ("POST", "pulls") => serde_json::from_value::<g::PullsCreateBody>(b).map(drop),
            ("PATCH", _) => serde_json::from_value::<g::PullsUpdateBody>(b).map(drop),
            ("POST", "stacks") => serde_json::from_value::<g::StacksCreateBody>(b).map(drop),
            ("POST", "assignees") => {
                serde_json::from_value::<g::IssuesAddAssigneesBody>(b).map(drop)
            }
            ("DELETE", "assignees") => {
                serde_json::from_value::<g::IssuesRemoveAssigneesBody>(b).map(drop)
            }
            ("POST", "requested_reviewers") => {
                serde_json::from_value::<g::PullsRequestReviewersBody>(b).map(drop)
            }
            ("DELETE", "requested_reviewers") => {
                serde_json::from_value::<g::PullsRemoveRequestedReviewersBody>(b).map(drop)
            }
            ("PUT", "labels") => serde_json::from_value::<g::IssuesSetLabelsBody>(b).map(drop),
            ("POST", "graphql") => Ok(()),
            other => panic!("no generated type for {other:?}"),
        };
        ok.unwrap_or_else(|e| panic!("{} {}: {e}", r.method, r.path));
        seen += 1;
    }
    assert!(seen >= 8, "{reqs:#?}");
}

#[test]
fn a_required_signatures_rule_is_found_in_a_recorded_rules_reply() {
    // a branch of bdelanghe/cake that a ruleset makes require signatures; toolpath's pr/01 branch
    // has no rules at all
    let signed = cake_gh::signature_rules(&golden(
        "github/rules/bdelanghe-cake-golden-required-signatures.json",
    ))
    .unwrap();
    assert_eq!(signed.len(), 1, "{signed:?}");
    let tp = golden("github/rules/empathic-toolpath-pr-01-convo-breakdowns.json");
    assert!(cake_gh::signature_rules(&tp).unwrap().is_empty());
}
