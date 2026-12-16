use cake_core::cut::Cut;
use cake_gh::{Fake, plan_pr};
use serde_json::json;

fn cut(extra: &str) -> Cut {
    Cut::parse(&format!(
        "[meta]\nbase='main'\n\
         [[slice]]\nid='pr/1'\ntitle='sponge'\nbody='the base layer'\ntake=['a']\n\
         [[slice]]\nid='pr/2'\ntitle='frosting'\ntake=['b']\n\
         [[slice]]\nid='pr/3'\ntitle='slice and recipe'\ntake=['c']\n{extra}\
         [fridge]\ntake=[]\n"
    ))
    .unwrap()
}

#[test]
fn a_chain_becomes_three_prs_then_one_stack_bottom_to_top() {
    let all = plan_pr(&cut(""), "bdelanghe/cake-demo").unwrap();
    // every PR carries the cake label: one set-labels request after each create
    let labels: Vec<_> = all.iter().filter(|r| r.path.ends_with("/labels")).collect();
    assert_eq!(labels.len(), 3, "{all:#?}");
    assert!(labels.iter().all(|r| r.method == "PUT" && r.body == json!({"labels": ["cake"]})));
    assert_eq!(labels[0].path, "/repos/bdelanghe/cake-demo/issues/{pr:pr/1}/labels");
    let reqs: Vec<_> = all.iter().filter(|r| !r.path.ends_with("/labels")).collect();
    assert_eq!(reqs.len(), 4, "3 PRs + 1 stack: {reqs:#?}");
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/bdelanghe/cake-demo/pulls");
    assert_eq!(reqs[0].body["title"], "sponge");
    assert_eq!(reqs[0].body["body"], "the base layer");
    assert_eq!(reqs[0].body["base"], "main");
    assert_eq!(reqs[0].body["head"], "cake/pr/1");
    assert_eq!(
        reqs[1].body["base"], "cake/pr/1",
        "each PR is based on the one below"
    );
    assert_eq!(reqs[2].body["base"], "cake/pr/2");
    assert_eq!(reqs[3].path, "/repos/bdelanghe/cake-demo/stacks");
    assert_eq!(
        reqs[3].body["pull_requests"],
        json!([{"$pr": "pr/1"}, {"$pr": "pr/2"}, {"$pr": "pr/3"}]),
        "placeholders until the PR numbers exist"
    );
}

#[test]
fn an_independent_slice_is_its_own_pr_on_main_and_not_in_the_stack() {
    let c = Cut::parse(
        "[meta]\nbase='main'\n\
         [[slice]]\nid='pr/1'\ntitle='one'\ntake=['a']\n\
         [[slice]]\nid='pr/2'\ntitle='two'\ntake=['b']\n\
         [[slice]]\nid='pr/3'\ntitle='solo'\nbase='main'\ntake=['c']\n\
         [fridge]\ntake=[]\n",
    )
    .unwrap();
    let reqs = plan_pr(&c, "o/r").unwrap();
    let solo = reqs.iter().find(|r| r.body["title"] == "solo").unwrap();
    assert_eq!(solo.body["base"], "main");
    let stacks: Vec<_> = reqs
        .iter()
        .filter(|r| r.path.ends_with("/stacks"))
        .collect();
    assert_eq!(
        stacks.len(),
        1,
        "one stack for pr/1 -> pr/2; the solo PR has none"
    );
    assert_eq!(
        stacks[0].body["pull_requests"],
        json!([{"$pr": "pr/1"}, {"$pr": "pr/2"}])
    );
}

#[test]
fn the_fridge_is_never_a_pr() {
    let reqs = plan_pr(&cut(""), "o/r").unwrap();
    assert!(reqs.iter().all(|r| !r.body.to_string().contains("fridge")));
}

#[test]
fn running_the_plan_against_fakehub_gives_stack_4_of_prs_1_2_3() {
    let mut fake = Fake::default();
    let numbers = fake
        .run(&plan_pr(&cut(""), "bdelanghe/cake-demo").unwrap())
        .unwrap();
    assert_eq!(
        numbers,
        [
            ("pr/1".to_string(), 1),
            ("pr/2".to_string(), 2),
            ("pr/3".to_string(), 3)
        ]
    );
    assert_eq!(fake.stacks().len(), 1);
    assert_eq!(
        fake.stacks()[0].number,
        4,
        "a stack is numbered from the issue and PR sequence"
    );
    assert_eq!(fake.stacks()[0].pull_requests, [1, 2, 3]);
}

#[test]
fn fakehub_refuses_what_github_refuses_and_names_unknown_routes() {
    let mut f = Fake::default();
    let mk = |f: &mut Fake, head: &str, base: &str| {
        f.handle(
            "POST",
            "/repos/o/r/pulls",
            json!({"title":"t","head":head,"base":base,"body":""}),
        )
        .unwrap()
        .1["number"]
            .as_u64()
            .unwrap()
    };
    let a = mk(&mut f, "a", "main");
    let b = mk(&mut f, "b", "a");
    let c = mk(&mut f, "c", "main"); // not based on b
    // out of order: top first
    let (st, _) = f
        .handle("POST", "/repos/o/r/stacks", json!({"pull_requests":[b, a]}))
        .unwrap();
    assert_eq!(
        st, 422,
        "a stack goes bottom to top, each PR on the one below"
    );
    let (st, _) = f
        .handle("POST", "/repos/o/r/stacks", json!({"pull_requests":[a, c]}))
        .unwrap();
    assert_eq!(st, 422, "c is not based on a's branch");
    let (st, body) = f
        .handle("POST", "/repos/o/r/stacks", json!({"pull_requests":[a, b]}))
        .unwrap();
    assert_eq!((st, body["number"].as_u64()), (201, Some(4)));
    let (st, _) = f
        .handle("POST", "/repos/o/r/stacks", json!({"pull_requests":[a, b]}))
        .unwrap();
    assert_eq!(st, 422, "a PR is in one stack at a time");
    let d = mk(&mut f, "d", "b");
    let (st, _) = f
        .handle(
            "POST",
            "/repos/o/r/stacks/4/add",
            json!({"pull_requests":[d]}),
        )
        .unwrap();
    assert_eq!(st, 200);
    assert_eq!(f.stacks()[0].pull_requests, [a, b, d]);
    let (st, _) = f
        .handle("POST", "/repos/o/r/stacks/4/unstack", json!(null))
        .unwrap();
    assert_eq!(st, 204, "every PR unstacked: the stack dissolves");
    assert!(f.stacks().is_empty());
    let (st, body) = f.handle("GET", "/repos/o/r/stacks", json!(null)).unwrap();
    assert_eq!(st, 200);
    assert_eq!(body, json!([]), "unstacked above");
    let (st, body) = f.handle("GET", "/repos/o/r/nope", json!(null)).unwrap();
    assert_eq!(st, 404);
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("GET /repos/o/r/nope"),
        "{body}"
    );
}

#[test]
fn branches_follow_the_plans_naming_rule_and_a_pinned_head_is_kept() {
    let c = Cut::parse(
        "[meta]\nbase='main'\nbranch='stack/{n}-{slug}'\n\
         [[slice]]\nid='00-agents'\ntitle='test(agents): x'\noutcome='Agents run from pinned binaries'\ntake=['a']\n\
         [[slice]]\nid='01-convo'\ntitle='fix(convo): y'\nhead='pr/01-convo-breakdowns'\ntake=['b']\n\
         [[slice]]\nid='02-z'\ntitle='z'\ntake=['c']\n\
         [fridge]\ntake=[]\n",
    )
    .unwrap();
    assert_eq!(cake_gh::head_of(&c, "00-agents"), "stack/1-agents-run-from");
    // an open PR keeps its head: GitHub closes a PR whose head branch is renamed
    assert_eq!(cake_gh::head_of(&c, "01-convo"), "pr/01-convo-breakdowns");
    // no outcome: the slug is the id's
    assert_eq!(cake_gh::head_of(&c, "02-z"), "stack/3-02z");
    // no head_prefix: a slice's branch is its qual's tag, literally, every ':' a '/', no prefix
    let one = |meta: &str, qual: &str| {
        Cut::parse(&format!("[meta]\nbase='main'\n{meta}\n[[slice]]\nid='buy-credits'\ntitle='t'\n{qual}\ntake=['a']\n[fridge]\ntake=[]\n"))
    };
    let head = |meta: &str, qual: &str| cake_gh::head_of(&one(meta, qual).unwrap(), "buy-credits");
    assert_eq!(head("", "qual='quality:buy-credits'"), "quality/buy-credits");
    assert_eq!(head("", "qual='a:b:c'"), "a/b/c");
    // no colon, no slash: nothing is added
    assert_eq!(head("", "qual='buy-credits'"), "buy-credits");
    // explicit overrides still win: head_prefix, then the branch template
    assert_eq!(head("head_prefix='pr/'", "qual='quality:buy-credits'"), "pr/buy-credits");
    assert_eq!(head("branch='stack/{n}-{id}'", "qual='quality:buy-credits'"), "stack/1-buy-credits");
    // a plan written before quals (no slice carries one) keeps cake/
    assert_eq!(head("", ""), "cake/buy-credits");
    // refused, not rewritten: a tag git would not take, and one that would not map back
    for bad in ["quality::x", "quality:x.lock", "quality:a b", "quality/x", ":x", "x:"] {
        let e = one("", &format!("qual={bad:?}")).unwrap_err().to_string();
        assert!(e.contains("slice buy-credits") && e.contains(bad), "{bad}: {e}");
    }
    // a slice with no qual in a plan whose slices carry quals is refused, naming it
    let e = Cut::parse(
        "[meta]\nbase='main'\n[[slice]]\nid='a'\nqual='quality:a'\ntake=['a']\n[[slice]]\nid='orphan'\ntake=['b']\n[fridge]\ntake=[]\n",
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("slice orphan has no qual"), "{e}");
    assert_eq!(cake_core::cut::qual_branch("quality:buy-credits").unwrap().replace('/', ":"), "quality:buy-credits");
    let reqs = plan_pr(&c, "o/r").unwrap();
    let creates: Vec<_> = reqs.iter().filter(|r| r.path.ends_with("/pulls")).collect();
    assert_eq!(creates[1].body["base"], "stack/1-agents-run-from");
    assert_eq!(
        cake_gh::reader_title(1, 15, " Agents run from pinned binaries "),
        "1/15 Agents run from pinned binaries"
    );
}

/// A pull request's base, created or retargeted, is never free text: it is the plan's trunk or
/// the branch of an earlier slice. Retargets do not pass the push guard (they move no branch);
/// this is what bounds them.
#[test]
fn every_base_cake_asks_for_is_the_trunk_or_the_slice_below() {
    let c = Cut::parse(
        "[meta]\nbase='origin/develop'\ntrunk='develop'\n\
         [[slice]]\nid='one'\ntitle='one'\ntake=['a']\n\
         [[slice]]\nid='two'\ntitle='two'\ntake=['b']\n\
         [[slice]]\nid='three'\ntitle='three'\nbase='develop'\ntake=['c']\n\
         [fridge]\ntake=[]\n",
    )
    .unwrap();
    let ws = cake_gh::wants(&c).unwrap().list;
    assert_eq!(ws.len(), 3);
    for (i, w) in ws.iter().enumerate() {
        assert!(
            w.base == "develop" || ws[..i].iter().any(|x| x.head == w.base),
            "{}: base {}",
            w.slice,
            w.base
        );
    }
    assert_eq!(ws[1].base, ws[0].head);
    assert_eq!((ws[0].base.as_str(), ws[2].base.as_str()), ("develop", "develop"));
}

/// No pull request is opened from a trunk: a slice whose branch is the plan's trunk, or `main`
/// under a plan with another trunk, is refused when the plan is read, before any request exists.
#[test]
fn a_slice_whose_branch_is_a_trunk_is_refused() {
    for (meta, head) in [
        ("base='main'", "main"),
        ("base='develop'", "develop"),
        ("base='develop'", "main"),
        ("base='origin/main'\ntrunk='cake/trunk'", "cake/trunk"),
    ] {
        let c = Cut::parse(&format!(
            "[meta]\n{meta}\n[[slice]]\nid='one'\ntitle='one'\nhead='{head}'\ntake=['a']\n[fridge]\ntake=[]\n"
        ))
        .unwrap();
        let e = plan_pr(&c, "o/r").unwrap_err();
        assert!(format!("{e}").contains("is a trunk"), "{meta} {head}: {e}");
    }
}
