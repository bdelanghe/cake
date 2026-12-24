//! `serve pr --update`: serving a cake onto what GitHub already has open. The open state is the
//! recorded toolpath stack (#359..#370) or a fakehub.

mod common;

use cake_core::cut::Cut;
use cake_gh::{
    Fake, Pr, Stack, app_footer, plan_pr, plan_update, plan_update_with, substitute, wants,
};
use common::{conforms, spec, toolpath_open_stack};
use serde_json::{Value, json};

/// A cut whose slices are the open stack's PRs, in order, each on the one before, with the titles
/// and bodies GitHub holds: what `plan --from-pr-records --linear` drafts when the records match.
fn cut_of(prs: &[Pr], extra: &str) -> Cut {
    let q = |s: &str| toml::Value::String(s.to_string()).to_string();
    let mut t = "[meta]\nbase = \"77dc16a\"\ntrunk = \"main\"\nhead_prefix = \"\"\n".to_string();
    for p in prs {
        t += &format!(
            "[[slice]]\nid = {}\ntitle = {}\nbody = {}\ndraft = {}\ntake = [{}]\n",
            q(&p.head),
            q(&p.title),
            q(app_footer(&p.body).0),
            p.draft,
            q(&format!("{}/**", p.head))
        );
    }
    t += extra;
    t += "[fridge]\ntake = []\n";
    Cut::parse(&t).unwrap()
}

/// The recorded stack as cake leaves it now: every PR ready. (The recording has drafts, cut by an
/// earlier cake; serving marks those ready, which
/// `a_draft_left_by_an_earlier_cake_is_marked_ready_and_a_plan_draft_flag_changes_nothing` covers.)
fn toolpath_open_stack_ready() -> Vec<Pr> {
    let mut prs = toolpath_open_stack();
    for p in &mut prs {
        p.draft = false;
    }
    prs
}

#[test]
fn the_open_toolpath_stack_served_onto_itself_changes_no_pr_and_makes_the_native_stack() {
    let prs = toolpath_open_stack_ready();
    let u = plan_update(&cut_of(&prs, ""), "empathic/toolpath", &prs, &[]).unwrap();
    // every branch, base, title and body already matches: no PR is created or patched. These were
    // cut before every PR carried the cake label, so each gets it, keeping the labels it has
    let (labels, rest): (Vec<_>, Vec<_>) =
        u.requests.iter().partition(|r| r.path.ends_with("/labels"));
    assert_eq!(labels.len(), 12, "{:#?}", u.requests);
    for (r, p) in labels.iter().zip(&prs) {
        assert_eq!(r.method, "PUT");
        assert_eq!(r.path, format!("/repos/empathic/toolpath/issues/{}/labels", p.number));
        assert_eq!(r.body["labels"], json!(cake_gh::with_cake(&p.labels)));
    }
    assert!(rest.iter().all(|r| r.path.ends_with("/stacks")), "{rest:#?}");
    // #359..#370 is base-chained but not a native stack (golden stacks-pull_request-359.json)
    assert_eq!(rest.len(), 1);
    assert_eq!(
        rest[0].body["pull_requests"],
        json!((359..=370).collect::<Vec<u64>>())
    );
    let fields: Vec<&str> = u.differences.iter().map(|d| d.field.as_str()).collect();
    assert_eq!(fields.iter().filter(|f| **f == "draft").count(), 0);
    assert_eq!(fields.iter().filter(|f| **f == "stack").count(), 1);
    assert_eq!(fields.iter().filter(|f| **f == "labels").count(), 12);
    assert_eq!(fields.len(), 13, "{:#?}", u.differences);
    for r in &u.requests {
        conforms(&spec(), r).unwrap();
    }
}

#[test]
fn a_slice_dropped_from_the_middle_retargets_the_next_pr_and_names_the_dropped_one() {
    let prs = toolpath_open_stack_ready();
    // without pr/06-resume-fixes (#361): pr/07 (#362) now sits on pr/02
    let kept: Vec<Pr> = prs
        .iter()
        .filter(|p| p.head != "pr/06-resume-fixes")
        .cloned()
        .collect();
    let u = plan_update(&cut_of(&kept, ""), "empathic/toolpath", &prs, &[]).unwrap();
    let patch: Vec<_> = u.requests.iter().filter(|r| r.method == "PATCH").collect();
    assert_eq!(patch.len(), 1);
    assert_eq!(patch[0].path, "/repos/empathic/toolpath/pulls/362");
    assert_eq!(patch[0].body, json!({"base": "pr/02-goldens-core"}));
    let unserved: Vec<_> = u
        .differences
        .iter()
        .filter(|d| d.field == "unserved")
        .collect();
    assert_eq!(unserved.len(), 1);
    assert_eq!(unserved[0].pr, Some(361));
    assert!(
        u.differences
            .iter()
            .any(|d| d.field == "base" && d.pr == Some(362)),
        "{:#?}",
        u.differences
    );
    for r in &u.requests {
        conforms(&spec(), r).unwrap();
    }
}

#[test]
fn a_new_slice_on_top_is_a_new_pr_on_the_top_branch_and_joins_the_stack() {
    let prs = toolpath_open_stack();
    let top =
        "[[slice]]\nid = \"pr/118-ci-hardening\"\ntitle = \"ci: hardening\"\ntake = [\"x\"]\n";
    let u = plan_update(&cut_of(&prs, top), "empathic/toolpath", &prs, &[]).unwrap();
    let create = u
        .requests
        .iter()
        .find(|r| r.path.ends_with("/pulls"))
        .unwrap();
    assert_eq!(create.body["head"], "pr/118-ci-hardening");
    assert_eq!(create.body["base"], "pr/15-no-secrets");
    let stack = u.requests.last().unwrap();
    assert_eq!(
        stack.body["pull_requests"].as_array().unwrap().last(),
        Some(&json!({"$pr": "pr/118-ci-hardening"}))
    );
    let mut sent = stack.clone();
    substitute(&mut sent.body, &[("pr/118-ci-hardening".into(), 371)]).unwrap();
    conforms(&spec(), &sent).unwrap();
}

#[test]
fn a_title_or_body_that_drifted_is_patched_in_place() {
    let prs = toolpath_open_stack();
    let mut want = prs.clone();
    want[0].title = "fix(convo): breakdowns survive extraction".into();
    let u = plan_update(&cut_of(&want, ""), "empathic/toolpath", &prs, &[]).unwrap();
    let patch = u.requests.iter().find(|r| r.method == "PATCH").unwrap();
    assert_eq!(patch.path, "/repos/empathic/toolpath/pulls/359");
    assert_eq!(
        patch.body,
        json!({"title": "fix(convo): breakdowns survive extraction"})
    );
    conforms(&spec(), patch).unwrap();
}

/// Serve a cut on a fakehub, then read back what is open, the way `--update` does.
fn state(f: &mut Fake) -> (Vec<Pr>, Vec<Stack>) {
    let (_, open) = f
        .handle("GET", "/repos/o/r/pulls?state=open", Value::Null)
        .unwrap();
    let (_, stacks) = f.handle("GET", "/repos/o/r/stacks", Value::Null).unwrap();
    (
        open.as_array()
            .unwrap()
            .iter()
            .map(|v| Pr::from_github(v).unwrap())
            .collect(),
        stacks
            .as_array()
            .unwrap()
            .iter()
            .map(|v| Stack::from_github(v).unwrap())
            .collect(),
    )
}

fn chain(ids: &[&str]) -> Cut {
    let mut t = "[meta]\nbase='main'\n".to_string();
    for id in ids {
        t += &format!("[[slice]]\nid='{id}'\ntitle='{id}'\ntake=['{id}']\n");
    }
    Cut::parse(&(t + "[fridge]\ntake=[]\n")).unwrap()
}

#[test]
fn on_fakehub_a_served_cake_is_unchanged_and_a_grown_one_extends_its_stack() {
    let mut f = Fake::default();
    f.run(&plan_pr(&chain(&["a", "b"]), "o/r").unwrap())
        .unwrap();
    let (open, stacks) = state(&mut f);
    let same = plan_update(&chain(&["a", "b"]), "o/r", &open, &stacks).unwrap();
    assert!(
        same.requests.is_empty() && same.differences.is_empty(),
        "{same:#?}"
    );

    let grown = plan_update(&chain(&["a", "b", "c"]), "o/r", &open, &stacks).unwrap();
    let paths: Vec<&str> = grown.requests.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        ["/repos/o/r/pulls", "/repos/o/r/issues/{pr:c}/labels", "/repos/o/r/stacks/3/add"]
    );
    f.run(&grown.requests).unwrap();
    assert_eq!(f.stacks()[0].pull_requests, [1, 2, 4]);
    let (open, stacks) = state(&mut f);
    let again = plan_update(&chain(&["a", "b", "c"]), "o/r", &open, &stacks).unwrap();
    assert!(again.requests.is_empty(), "{again:#?}");
}

#[test]
fn on_fakehub_a_reordered_cake_retargets_and_remakes_its_stack() {
    let mut f = Fake::default();
    f.run(&plan_pr(&chain(&["a", "b", "c"]), "o/r").unwrap())
        .unwrap();
    let (open, stacks) = state(&mut f);
    // c moves below b
    let u = plan_update(&chain(&["a", "c", "b"]), "o/r", &open, &stacks).unwrap();
    let sent: Vec<(&str, &str)> = u
        .requests
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        sent,
        [
            ("POST", "/repos/o/r/stacks/4/unstack"),
            ("PATCH", "/repos/o/r/pulls/3"),
            ("PATCH", "/repos/o/r/pulls/2"),
            ("POST", "/repos/o/r/stacks"),
        ]
    );
    // the order matters: GitHub refuses a base change while the pull request is in a stack
    let (st, reply) = f
        .handle("PATCH", "/repos/o/r/pulls/3", serde_json::json!({"base": "cake/a"}))
        .unwrap();
    assert_eq!(st, 422, "{reply}");
    assert!(reply["message"].as_str().unwrap().contains("part of a stack"));
    f.run(&u.requests).unwrap();
    assert_eq!(f.stacks().len(), 1);
    assert_eq!(f.stacks()[0].pull_requests, [1, 3, 2]);
}

#[test]
fn an_app_footer_is_githubs_not_the_cakes_and_survives_a_body_patch() {
    let prs = toolpath_open_stack();
    let (body, footer) = app_footer(&prs[0].body);
    assert!(footer.starts_with("<!-- codesmith:footer -->"), "{footer}");
    assert!(footer.trim_end().ends_with("<!-- /codesmith:footer -->"));
    assert!(body.starts_with("# fix(convo): per-turn token breakdowns"));
    assert_eq!(app_footer("no footer"), ("no footer", ""));
    let mut want = prs.clone();
    want[0].body = "a new body".into();
    let u = plan_update(&cut_of(&want, ""), "empathic/toolpath", &prs, &[]).unwrap();
    let patch = u.requests.iter().find(|r| r.method == "PATCH").unwrap();
    let sent = patch.body["body"].as_str().unwrap();
    assert!(
        sent.starts_with("a new body\n\n<!-- codesmith:footer -->"),
        "{sent}"
    );
    assert_eq!(app_footer(sent).1, footer);
}

/// `cut_of` with extra plan lines for the first slice.
fn cut_first(prs: &[Pr], first: &str) -> Cut {
    let mut c = cut_of(prs, "");
    let s = &mut c.slices[0];
    let extra: toml::Table = toml::from_str(first).unwrap();
    let get = |k: &str| {
        extra.get(k).map(|v| {
            v.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
    };
    s.assignees = get("assignees");
    s.reviewers = get("reviewers");
    s.labels = get("labels");
    s.draft = extra.get("draft").and_then(|v| v.as_bool());
    c
}

#[test]
fn the_plan_owns_reviewers_assignees_and_labels_and_github_is_made_to_match() {
    let prs = toolpath_open_stack_ready();
    // #359 is ready with reviewer requested (recorded); the plan says no reviewers, one label, and
    // names an assignee. The PR's checks are passing (people are no longer held back), so the
    // assignee is asked at once
    let c = cut_first(
        &prs,
        "reviewers = []\nassignees = [\"bdelanghe\"]\nlabels = [\"cake\"]",
    );
    let mut w = wants(&c).unwrap();
    for x in &mut w.list {
        x.defer_people = false;
    }
    let u = plan_update_with(&w, "empathic/toolpath", &prs, &[]).unwrap();
    let mine: Vec<_> = u
        .requests
        .iter()
        .filter(|r| r.path.contains("/359/") || r.path == "/graphql")
        .collect();
    let sent: Vec<(&str, &str)> = mine
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        sent,
        [
            ("POST", "/repos/empathic/toolpath/issues/359/assignees"),
            (
                "DELETE",
                "/repos/empathic/toolpath/pulls/359/requested_reviewers"
            ),
            ("PUT", "/repos/empathic/toolpath/issues/359/labels"),
        ]
    );
    assert_eq!(mine[0].body, json!({"assignees": ["bdelanghe"]}));
    assert_eq!(mine[1].body, json!({"reviewers": ["reviewer"]}));
    let fields: Vec<&str> = u
        .differences
        .iter()
        .filter(|d| d.pr == Some(359))
        .map(|d| d.field.as_str())
        .collect();
    assert_eq!(fields, ["assignees", "reviewers", "labels"]);
    for r in mine.iter().filter(|r| r.path != "/graphql") {
        conforms(&spec(), r).unwrap_or_else(|e| panic!("{} {}: {e}", r.method, r.path));
    }
    // absent fields are not managed: no request, no difference, but for the cake label, which
    // every PR cake serves carries (added to the labels GitHub has)
    let quiet = plan_update(
        &cut_first(&prs, ""),
        "empathic/toolpath",
        &prs,
        &[],
    )
    .unwrap();
    let on_359: Vec<_> = quiet
        .requests
        .iter()
        .filter(|r| r.path.contains("/359/") || r.path == "/graphql")
        .collect();
    assert_eq!(on_359.len(), 1, "{on_359:#?}");
    assert_eq!(on_359[0].path, "/repos/empathic/toolpath/issues/359/labels");
    assert_eq!(on_359[0].body["labels"], json!(cake_gh::with_cake(&prs[0].labels)));
}

#[test]
fn nobody_is_asked_until_the_prs_checks_are_passing_in_any_repository() {
    let people = |r: &cake_gh::Request| {
        r.path.ends_with("/requested_reviewers") || r.path.ends_with("/assignees")
    };
    // a new slice, whatever the repository: created ready (no draft flag), nobody asked; labels
    // are set
    for repo in ["empathic/x", "o/r"] {
        let mut c = chain(&["a"]);
        c.meta.repo = Some(repo.into());
        c.slices[0].reviewers = Some(vec!["octo".into()]);
        c.slices[0].assignees = Some(vec!["octo".into()]);
        c.slices[0].labels = Some(vec!["cake".into()]);
        let reqs = plan_pr(&c, "o/r").unwrap();
        assert!(reqs[0].body.get("draft").is_none(), "{reqs:?}");
        assert!(!reqs.iter().any(people), "{reqs:?}");
        assert!(reqs.iter().any(|r| r.path.ends_with("/labels")), "{reqs:?}");
    }
    let mut c = chain(&["a"]);
    c.slices[0].reviewers = Some(vec!["octo".into()]);
    c.slices[0].assignees = Some(vec!["octo".into()]);
    c.slices[0].labels = Some(vec!["cake".into()]);
    let reqs = plan_pr(&c, "o/r").unwrap();
    // the open PR with someone else asked: nobody is added, nobody is removed
    let mut f = Fake::default();
    f.run(&reqs).unwrap();
    let (open, _) = state(&mut f);
    let n = open[0].number;
    f.handle(
        "POST",
        &format!("/repos/o/r/pulls/{n}/requested_reviewers"),
        json!({"reviewers": ["someone"]}),
    )
    .unwrap();
    let (open, stacks) = state(&mut f);
    let u = plan_update(&c, "o/r", &open, &stacks).unwrap();
    assert!(u.requests.is_empty() && u.differences.is_empty(), "{u:?}");
    // once the PR's checks are passing the people the slice names are asked at once
    let mut w = wants(&c).unwrap();
    for x in &mut w.list {
        x.defer_people = false;
    }
    let u = plan_update_with(&w, "o/r", &open, &stacks).unwrap();
    assert_eq!(u.requests.iter().filter(|r| people(r)).count(), 3, "{u:?}");
    let reqs = cake_gh::plan_pr_with(&w, "o/r").unwrap();
    assert!(reqs.iter().any(people), "{reqs:?}");
}

#[test]
fn a_red_pr_gives_back_the_people_cake_asked_and_asks_them_again_once_green() {
    // Bobby 2026-12-12: "make sure nothing in failing is in alex review"
    let mut c = chain(&["a"]);
    c.slices[0].reviewers = Some(vec!["octo".into()]);
    c.slices[0].assignees = Some(vec!["octo".into()]);
    let mut f = Fake::default();
    f.run(&plan_pr(&c, "o/r").unwrap()).unwrap();
    let with = |defer: bool, withdraw: bool| {
        let mut w = wants(&c).unwrap();
        for x in &mut w.list {
            x.defer_people = defer;
            x.withdraw_people = withdraw;
        }
        w
    };
    // green: the people the slice names are asked; someone else is asked by hand beside them
    let (open, stacks) = state(&mut f);
    f.run(&plan_update_with(&with(false, false), "o/r", &open, &stacks).unwrap().requests)
        .unwrap();
    let n = open[0].number;
    f.handle(
        "POST",
        &format!("/repos/o/r/pulls/{n}/requested_reviewers"),
        json!({"reviewers": ["someone"]}),
    )
    .unwrap();
    let (open, stacks) = state(&mut f);
    assert_eq!(open[0].reviewers, ["octo", "someone"]);
    assert_eq!(open[0].assignees, ["octo"]);
    // red: octo comes off as reviewer and assignee, and that is drift until done; someone stays
    let u = plan_update_with(&with(true, true), "o/r", &open, &stacks).unwrap();
    let sent: Vec<(&str, &str)> =
        u.requests.iter().map(|r| (r.method.as_str(), r.path.as_str())).collect();
    assert_eq!(
        sent,
        [
            ("DELETE", format!("/repos/o/r/issues/{n}/assignees").as_str()),
            ("DELETE", format!("/repos/o/r/pulls/{n}/requested_reviewers").as_str()),
        ]
    );
    assert_eq!(u.requests[1].body, json!({"reviewers": ["octo"]}));
    let fields: Vec<&str> = u.differences.iter().map(|d| d.field.as_str()).collect();
    assert_eq!(fields, ["assignees", "reviewers"]);
    f.run(&u.requests).unwrap();
    let (open, stacks) = state(&mut f);
    assert_eq!(open[0].reviewers, ["someone"]);
    assert!(open[0].assignees.is_empty());
    // still red, people withheld: what ice --check reads matches the plan, nothing to send
    let u = plan_update_with(&with(true, true), "o/r", &open, &stacks).unwrap();
    assert!(u.requests.is_empty() && u.differences.is_empty(), "{u:?}");
    // pending again (a new push): nobody is added, nobody removed
    let u = plan_update_with(&with(true, false), "o/r", &open, &stacks).unwrap();
    assert!(u.requests.is_empty() && u.differences.is_empty(), "{u:?}");
    // green again: octo is asked again (and, green, the plan owns the whole list, as before)
    let u = plan_update_with(&with(false, false), "o/r", &open, &stacks).unwrap();
    let back: Vec<(&str, &Value)> = u
        .requests
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| (r.path.as_str(), &r.body))
        .collect();
    assert_eq!(back.len(), 2, "{u:?}");
    assert!(back.iter().any(|(_, b)| **b == json!({"assignees": ["octo"]})), "{back:?}");
    assert!(back.iter().any(|(_, b)| **b == json!({"reviewers": ["octo"]})), "{back:?}");
}

#[test]
fn a_draft_left_by_an_earlier_cake_is_marked_ready_and_a_plan_draft_flag_changes_nothing() {
    let mut c = chain(&["a"]);
    // read for old plans, ignored: the plan says draft, the PR is still opened ready
    c.slices[0].draft = Some(true);
    let reqs = plan_pr(&c, "o/r").unwrap();
    assert!(reqs[0].body.get("draft").is_none(), "{reqs:?}");
    let mut f = Fake::default();
    f.run(&reqs).unwrap();
    let (open, stacks) = state(&mut f);
    let a = &open[0];
    assert!(!a.draft);
    // someone (or an earlier cake) makes it a draft: serving marks it ready, by node id
    f.handle(
        "POST",
        "/graphql",
        json!({"query": "mutation($id: ID!) { convertPullRequestToDraft(input: {pullRequestId: $id}) { pullRequest { isDraft } } }", "variables": {"id": a.node_id}}),
    )
    .unwrap();
    let (open, stacks2) = state(&mut f);
    assert!(open[0].draft);
    let _ = stacks;
    let u = plan_update(&c, "o/r", &open, &stacks2).unwrap();
    let fields: Vec<&str> = u.differences.iter().map(|d| d.field.as_str()).collect();
    assert_eq!(fields, ["draft"], "{u:?}");
    let g: Vec<_> = u.requests.iter().filter(|r| r.path == "/graphql").collect();
    assert_eq!(g.len(), 1, "{u:?}");
    assert!(
        g[0].body["query"]
            .as_str()
            .unwrap()
            .contains("markPullRequestReadyForReview(input: {pullRequestId: $id})")
    );
    assert_eq!(g[0].body["variables"]["id"], json!(open[0].node_id));
    f.run(&u.requests).unwrap();
    let (open, stacks3) = state(&mut f);
    assert!(!open[0].draft);
    assert!(plan_update(&c, "o/r", &open, &stacks3).unwrap().differences.is_empty());
}

#[test]
fn the_draft_mutations_are_the_ones_githubs_graphql_schema_publishes() {
    let schema = common::golden_text("graphql/pull-request-draft.graphql");
    for m in ["convertPullRequestToDraft", "markPullRequestReadyForReview"] {
        assert!(schema.contains(&format!("  {m}(")), "{m}");
    }
    assert_eq!(schema.matches("pullRequestId: ID!").count(), 2);
}

#[test]
fn on_fakehub_a_new_slice_gets_its_state_and_a_drifted_one_is_put_back() {
    let mut c = chain(&["a", "b"]);
    c.slices[1].assignees = Some(vec!["bdelanghe".into()]);
    c.slices[1].reviewers = Some(vec!["octo".into()]);
    c.slices[1].labels = Some(vec!["cake".into()]);
    c.slices[1].draft = Some(false);
    let mut f = Fake::default();
    // the new PR has no passing checks yet: it opens ready with its label (its state requests name
    // it {pr:b}, its number not known yet), and nobody is assigned or asked
    let reqs = plan_pr(&c, "o/r").unwrap();
    assert!(
        reqs.iter()
            .any(|r| r.path == "/repos/o/r/issues/{pr:b}/labels"),
        "{reqs:?}"
    );
    assert!(
        !reqs.iter().any(|r| r.path.ends_with("/assignees")
            || r.path.ends_with("/requested_reviewers")),
        "{reqs:?}"
    );
    f.run(&reqs).unwrap();
    let (open, stacks) = state(&mut f);
    let b = open.iter().find(|p| p.head == "cake/b").unwrap();
    assert!(!b.draft);
    assert!(b.assignees.is_empty() && b.reviewers.is_empty(), "{b:?}");
    // its checks pass (`cake serve pr --update` clears the hold): the people it names are asked
    let mut c = wants(&c).unwrap();
    for x in &mut c.list {
        x.defer_people = false;
    }
    let u = plan_update_with(&c, "o/r", &open, &stacks).unwrap();
    f.run(&u.requests).unwrap();
    let (open, stacks) = state(&mut f);
    let b = open.iter().find(|p| p.head == "cake/b").unwrap();
    assert_eq!(
        (&b.assignees, &b.reviewers, &b.labels),
        (
            &vec!["bdelanghe".to_string()],
            &vec!["octo".to_string()],
            &vec!["cake".to_string()]
        )
    );
    assert!(
        plan_update_with(&c, "o/r", &open, &stacks)
            .unwrap()
            .differences
            .is_empty()
    );
    // someone makes it a draft and requests another reviewer on GitHub: drift, and serving puts it back
    f.handle(
        "POST",
        "/graphql",
        json!({"query": "mutation($id: ID!) { convertPullRequestToDraft(input: {pullRequestId: $id}) { pullRequest { isDraft } } }", "variables": {"id": b.node_id}}),
    )
    .unwrap();
    f.handle(
        "POST",
        &format!("/repos/o/r/pulls/{}/requested_reviewers", b.number),
        json!({"reviewers": ["someone"]}),
    )
    .unwrap();
    let (open, stacks) = state(&mut f);
    let u = plan_update_with(&c, "o/r", &open, &stacks).unwrap();
    let fields: Vec<&str> = u.differences.iter().map(|d| d.field.as_str()).collect();
    assert_eq!(fields, ["draft", "reviewers"]);
    f.run(&u.requests).unwrap();
    let (open, stacks) = state(&mut f);
    assert!(
        plan_update_with(&c, "o/r", &open, &stacks)
            .unwrap()
            .differences
            .is_empty()
    );
}

#[test]
fn a_second_open_pr_from_a_plan_branch_is_outside_the_plan_though_its_branch_is_in_it() {
    let prs = toolpath_open_stack();
    // #999 is open from the same branch as #359, listed after it: the plan serves #359 only
    let mut open = prs.clone();
    let mut twin = prs[0].clone();
    twin.number = 999;
    open.push(twin);
    let cut = cut_of(&prs, "");
    let apart = |members: Vec<u64>| {
        let stacks = [Stack {
            number: 900,
            pull_requests: members,
        }];
        plan_update(&cut, "empathic/toolpath", &open, &stacks).unwrap()
    };
    // in another order than the plan's, so it is taken apart
    let u = apart(vec![360, 359, 999]);
    assert_eq!(u.unstacked.len(), 1, "{:#?}", u.unstacked);
    assert_eq!(u.unstacked[0].members, [360, 359, 999]);
    assert_eq!(u.unstacked[0].outside, [999], "{:#?}", u.unstacked);
    // without the twin, nothing of the stack is outside
    let u = apart(vec![360, 359]);
    assert_eq!(u.unstacked.len(), 1, "{:#?}", u.unstacked);
    assert!(u.unstacked[0].outside.is_empty(), "{:#?}", u.unstacked);
}

#[test]
fn a_ready_pr_whose_derived_title_and_body_changed_is_patched_in_the_same_order() {
    // #359 is ready for review (not a draft). The cut now derives another title and body (the
    // commit says 74-81 where the PR says 72-80): the PATCH is in the plan, so it is inside the
    // one signed order, and the ready PR does not keep text the cut no longer derives
    let prs = toolpath_open_stack_ready();
    assert!(!prs[0].draft);
    let mut moved = prs.clone();
    moved[0].title = "feat: schema migrations 74-81".into();
    moved[0].body = "Migrations 74-81.".into();
    let u = plan_update(&cut_of(&moved, ""), "empathic/toolpath", &prs, &[]).unwrap();
    let patch: Vec<_> = u
        .requests
        .iter()
        .filter(|r| r.method == "PATCH" && r.path.ends_with("/pulls/359"))
        .collect();
    assert_eq!(patch.len(), 1, "{:#?}", u.requests);
    assert_eq!(patch[0].body["title"], json!("feat: schema migrations 74-81"));
    // the app footer GitHub holds is kept under the new text
    assert!(
        patch[0].body["body"].as_str().unwrap().starts_with("Migrations 74-81."),
        "{:#?}",
        patch[0].body
    );
    let fields: Vec<&str> = u
        .differences
        .iter()
        .filter(|d| d.pr == Some(359))
        .map(|d| d.field.as_str())
        .collect();
    assert!(fields.contains(&"title") && fields.contains(&"body"), "{fields:?}");
    assert!(!fields.contains(&"draft"), "{fields:?}");
}

/// Typed words (`cake_core::words`): a person's ticks and which pull requests the stack line names are
/// no difference; any other edit is one, and is named.
#[test]
fn a_tick_is_kept_and_an_edit_is_seen() {
    let mut f = Fake::default();
    f.run(&plan_pr(&chain(&["a"]), "o/r").unwrap()).unwrap();
    let mut ws = wants(&chain(&["a"])).unwrap();
    let mut open = state(&mut f).0;
    let (w, p) = (&mut ws.list[0], &mut open[0]);
    (w.title, w.commit) = ("feat(a): add a".into(), Some("It was missing.".into()));
    w.body = "It was missing.\n\n- [ ] signed\n\nStack: on `main`.\n".into();
    (p.title, p.body) = (w.title.clone(), w.body.replace("[ ]", "[x]").replace('\n', "\r\n"));
    let texts = |ws: &_, open: &[Pr]| {
        let u = plan_update_with(ws, "o/r", open, &[]).unwrap();
        u.requests.iter().filter(|r| r.method == "PATCH" && !r.body["body"].is_null()).count()
    };
    assert_eq!((cake_gh::hand_edits(&ws.list[0], &open[0]), texts(&ws, &open)), (vec![], 0));
    let sent = open[0].body.clone();
    for (line, edited) in [
        ("Stack: on #12.", false),
        ("Stack: on #12, under #14.", false),
        ("Stack: on `stack/1-a`, under `stack/3-c`.", false),
        ("Stack: closes #12", true),
        ("Stack: on #12. Closes #13.", true),
        ("Stack: on #12, under #14, closes #15.", true),
        ("Stack: on `main and closes #12`.", true),
        ("Stack: on #, under #14.", true),
        ("Stack: on #12", true),
        ("Stack: ", true),
    ] {
        open[0].body = sent.replace("Stack: on `main`.", line);
        let want: &[&str] = if edited { &["description"] } else { &[] };
        assert_eq!(cake_gh::hand_edits(&ws.list[0], &open[0]), want, "{line}");
    }
    open[0].body = sent.replace("missing", "gone");
    assert_eq!((cake_gh::hand_edits(&ws.list[0], &open[0]), texts(&ws, &open)), (vec!["description"], 1));
    open[0].title = "my words".into();
    assert_eq!(cake_gh::hand_edits(&ws.list[0], &open[0]), ["title", "description"]);
}
