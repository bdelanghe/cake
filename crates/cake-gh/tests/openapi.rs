//! The GitHub shapes, checked against what GitHub publishes and what it really answered. Nothing
//! under tests/golden is written by hand: `openapi/` is an extract of github/rest-api-description,
//! `github/` holds recorded responses (see tests/golden/RECORD.sh).

mod common;

use cake_core::cut::Cut;
use cake_gh::{Fake, Pr, Request, Stack, plan_pr, substitute};
use common::{conforms, golden, spec, toolpath_open_stack};
use serde_json::{Value, json};

fn cut() -> Cut {
    Cut::parse(
        "[meta]\nbase='main'\n\
         [[slice]]\nid='pr/1'\ntitle='sponge'\nbody='the base layer'\ntake=['a']\n\
         [[slice]]\nid='pr/2'\ntitle='frosting'\ntake=['b']\n\
         [[slice]]\nid='pr/3'\ntitle='solo'\nbase='main'\ntake=['c']\n\
         [fridge]\ntake=[]\n",
    )
    .unwrap()
}

#[test]
fn the_spec_extract_names_its_source() {
    let s = spec();
    assert_eq!(s["source"]["repo"], "github/rest-api-description");
    assert_eq!(
        s["source"]["commit"],
        "c66e298030d4070b70a569dcd4268b3a041b5380"
    );
    // the native Stack API exists in the description: create, list, get, add, unstack
    for (m, p) in [
        ("post", "/repos/{owner}/{repo}/stacks"),
        ("get", "/repos/{owner}/{repo}/stacks"),
        ("get", "/repos/{owner}/{repo}/stacks/{stack_number}"),
        ("post", "/repos/{owner}/{repo}/stacks/{stack_number}/add"),
        (
            "post",
            "/repos/{owner}/{repo}/stacks/{stack_number}/unstack",
        ),
    ] {
        assert!(s["paths"][p][m]["operationId"].is_string(), "{m} {p}");
    }
}

#[test]
fn every_request_serve_pr_makes_is_in_the_published_description() {
    let s = spec();
    let mut reqs = plan_pr(&cut(), "bdelanghe/cake-demo").unwrap();
    // the stack's placeholders become PR numbers before it is sent
    let made = [("pr/1".into(), 1), ("pr/2".into(), 2), ("pr/3".into(), 3)];
    for r in &mut reqs {
        substitute(&mut r.body, &made).unwrap();
        r.path = cake_gh::substitute_path(&r.path, &made).unwrap();
    }
    assert!(reqs.iter().any(|r| r.path.ends_with("/stacks")));
    for r in &reqs {
        conforms(&s, r).unwrap_or_else(|e| panic!("{} {}: {e}", r.method, r.path));
    }
}

#[test]
fn the_checker_refuses_what_the_description_refuses() {
    let s = spec();
    let req = |m: &str, p: &str, b: Value| Request {
        method: m.into(),
        path: p.into(),
        body: b,
        slice: None,
    };
    let bad = [
        // a stack of one: minItems 2
        req("POST", "/repos/o/r/stacks", json!({"pull_requests": [1]})),
        // head is required
        req(
            "POST",
            "/repos/o/r/pulls",
            json!({"base": "main", "title": "t"}),
        ),
        // no such field
        req(
            "PATCH",
            "/repos/o/r/pulls/1",
            json!({"base": "main", "labels": []}),
        ),
        // unstack takes no body
        req(
            "POST",
            "/repos/o/r/stacks/7/unstack",
            json!({"pull_requests": [1]}),
        ),
        req(
            "POST",
            "/repos/o/r/stacks/x/add",
            json!({"pull_requests": [1]}),
        ),
        req("DELETE", "/repos/o/r/stacks/7", Value::Null),
    ];
    for r in &bad {
        assert!(
            conforms(&s, r).is_err(),
            "{} {} {}",
            r.method,
            r.path,
            r.body
        );
    }
    let good = [
        req("PATCH", "/repos/o/r/pulls/12", json!({"base": "pr/01-x"})),
        req(
            "POST",
            "/repos/o/r/stacks/7/add",
            json!({"pull_requests": [9]}),
        ),
        req("POST", "/repos/o/r/stacks/7/unstack", Value::Null),
        req(
            "GET",
            "/repos/o/r/pulls?head=o:pr/01-x&state=open",
            Value::Null,
        ),
        req("GET", "/repos/o/r/stacks?pull_request=359", Value::Null),
    ];
    for r in &good {
        conforms(&s, r).unwrap_or_else(|e| panic!("{} {}: {e}", r.method, r.path));
    }
}

#[test]
fn recorded_pull_requests_parse_and_the_open_toolpath_stack_is_base_chained() {
    let prs = toolpath_open_stack();
    assert_eq!(
        prs.iter().map(|p| p.number).collect::<Vec<_>>(),
        (359..=370).collect::<Vec<_>>()
    );
    assert_eq!(prs[0].head, "pr/01-convo-breakdowns");
    assert_eq!(prs[0].base, "main");
    assert!(!prs[0].draft && prs[1..].iter().all(|p| p.draft));
    for w in prs.windows(2) {
        assert_eq!(
            w[1].base, w[0].head,
            "#{} sits on #{}",
            w[1].number, w[0].number
        );
    }
    // a head no PR uses answers an empty list, not a 404
    assert_eq!(
        golden("github/toolpath/pulls-head-pr-118-ci-hardening.json"),
        json!([])
    );
}

#[test]
fn recorded_stacks_parse_carry_the_required_fields_and_share_the_issue_numbers() {
    let s = spec();
    let required = s["schemas"]["pull-request-stack-minimal"]["required"]
        .as_array()
        .unwrap()
        .clone();
    let listed = golden("github/toolpath/stacks.json");
    let listed = listed.as_array().unwrap();
    assert!(!listed.is_empty());
    let mut numbers = vec![];
    for v in listed {
        for r in &required {
            assert!(v.get(r.as_str().unwrap()).is_some(), "{r} missing in {v}");
        }
        let st = Stack::from_github(v).unwrap();
        assert!(!st.pull_requests.is_empty());
        numbers.push(st.number);
    }
    // stack numbers are not PR numbers: none of the stacks is an open PR of the recorded stack,
    // and they interleave with the PR numbers (stack #357 lies between PRs #356 and #359)
    let prs: Vec<u64> = toolpath_open_stack().iter().map(|p| p.number).collect();
    assert!(numbers.iter().all(|n| !prs.contains(n)));
    assert!(numbers.contains(&357));
    // creating takes two PRs (minItems 2), but a listed stack can hold one: #326 is [#324]
    let one = listed.iter().find(|v| v["number"] == 326).unwrap();
    assert_eq!(Stack::from_github(one).unwrap().pull_requests, [324]);
    // the open #359..#370 chain is not a native stack
    assert_eq!(
        golden("github/toolpath/stacks-pull_request-359.json"),
        json!([])
    );
}

#[test]
fn fakehub_answers_in_the_published_shapes() {
    let s = spec();
    let mut f = Fake::default();
    let mut nums = vec![];
    for (head, base) in [("a", "main"), ("b", "a")] {
        let (st, pr) = f
            .handle(
                "POST",
                "/repos/o/r/pulls",
                json!({"title": head, "head": head, "base": base}),
            )
            .unwrap();
        assert_eq!(st, 201);
        for r in s["schemas"]["pull-request-minimal"]["required"]
            .as_array()
            .unwrap()
        {
            assert!(pr.get(r.as_str().unwrap()).is_some(), "{r} missing in {pr}");
        }
        nums.push(Pr::from_github(&pr).unwrap().number);
    }
    let (st, one) = f
        .handle(
            "POST",
            "/repos/o/r/stacks",
            json!({"pull_requests": [nums[0]]}),
        )
        .unwrap();
    assert_eq!(st, 422, "minItems 2: {one}");
    assert!(one["documentation_url"].is_string());
    let (st, stack) = f
        .handle("POST", "/repos/o/r/stacks", json!({"pull_requests": nums}))
        .unwrap();
    assert_eq!(st, 201);
    let created = &s["paths"]["/repos/{owner}/{repo}/stacks"]["post"]["responses"]["201"];
    for r in created["required"].as_array().unwrap() {
        assert!(
            stack.get(r.as_str().unwrap()).is_some(),
            "{r} missing in {stack}"
        );
    }
    assert_eq!(stack["number"], 3, "the next number after PRs 1 and 2");
    assert_eq!(stack["base"]["ref"], "main");
    let (_, listed) = f
        .handle("GET", "/repos/o/r/stacks?pull_request=2", Value::Null)
        .unwrap();
    assert_eq!(
        Stack::from_github(&listed[0]).unwrap().pull_requests,
        [1, 2]
    );
    let (_, none) = f
        .handle("GET", "/repos/o/r/stacks?pull_request=9", Value::Null)
        .unwrap();
    assert_eq!(none, json!([]));
    let (_, found) = f
        .handle("GET", "/repos/o/r/pulls?head=o:b&state=open", Value::Null)
        .unwrap();
    assert_eq!(found[0]["number"], 2);
    // a base in a stack is refused; once the stack has come apart it changes
    let (st, refused) = f
        .handle("PATCH", "/repos/o/r/pulls/2", json!({"base": "main"}))
        .unwrap();
    assert_eq!(st, 422, "part of a stack: {refused}");
    let (st, _) = f
        .handle("POST", "/repos/o/r/stacks/3/unstack", Value::Null)
        .unwrap();
    assert_eq!(st, 204);
    let (st, patched) = f
        .handle(
            "PATCH",
            "/repos/o/r/pulls/2",
            json!({"base": "main", "title": "B"}),
        )
        .unwrap();
    assert_eq!(st, 200);
    assert_eq!(
        (&patched["base"]["ref"], &patched["title"]),
        (&json!("main"), &json!("B"))
    );
}

#[test]
fn real_creates_on_bdelanghe_cake_conform_and_the_stack_takes_the_next_issue_number() {
    let s = spec();
    // the requests that were sent, checked against the description, and GitHub's replies
    for (req, path) in [
        ("pulls-create-2", "/repos/bdelanghe/cake/pulls"),
        ("pulls-create-3", "/repos/bdelanghe/cake/pulls"),
        ("stacks-create-4", "/repos/bdelanghe/cake/stacks"),
    ] {
        let r = Request {
            method: "POST".into(),
            path: path.into(),
            body: golden(&format!("github/cake/{req}.request.json")),
            slice: None,
        };
        conforms(&s, &r).unwrap_or_else(|e| panic!("{req}: {e}"));
    }
    let required = |schema: &Value| -> Vec<String> {
        schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_string())
            .collect()
    };
    let p2 = golden("github/cake/pulls-create-2.json");
    let p3 = golden("github/cake/pulls-create-3.json");
    for (p, n, base) in [(&p2, 2, "main"), (&p3, 3, "gh/verified-shapes")] {
        for r in required(&s["schemas"]["pull-request-minimal"]) {
            assert!(p.get(&r).is_some(), "#{n}: {r} missing");
        }
        let pr = Pr::from_github(p).unwrap();
        assert_eq!((pr.number, pr.base.as_str()), (n, base));
    }
    let st = golden("github/cake/stacks-create-4.json");
    let created = &s["paths"]["/repos/{owner}/{repo}/stacks"]["post"]["responses"]["201"];
    for r in required(created) {
        assert!(st.get(&r).is_some(), "stack: {r} missing");
    }
    let stack = Stack::from_github(&st).unwrap();
    assert_eq!(stack.pull_requests, [2, 3]);
    assert_eq!(stack.number, 4, "after PRs #2 and #3, the stack is #4");
    assert_eq!(st["base"]["ref"], "main", "the bottom PR's base");
    let listed = golden("github/cake/stacks-pull_request-3.json");
    assert_eq!(Stack::from_github(&listed[0]).unwrap(), stack);
    // fakehub, sent the same requests after one earlier PR (#1, as on bdelanghe/cake), numbers
    // them the same and answers the stack with every top-level field GitHub did
    let mut f = Fake::default();
    f.handle(
        "POST",
        "/repos/o/r/pulls",
        json!({"head": "ci/ice-check-gate", "base": "main"}),
    )
    .unwrap();
    for (req, n) in [("pulls-create-2", 2), ("pulls-create-3", 3)] {
        let b = golden(&format!("github/cake/{req}.request.json"));
        let (code, reply) = f.handle("POST", "/repos/o/r/pulls", b).unwrap();
        assert_eq!((code, reply["number"].as_u64()), (201, Some(n)));
    }
    let (code, fake) = f
        .handle(
            "POST",
            "/repos/o/r/stacks",
            golden("github/cake/stacks-create-4.request.json"),
        )
        .unwrap();
    assert_eq!((code, &fake["number"]), (201, &json!(4)));
    for k in st.as_object().unwrap().keys() {
        assert!(fake.get(k).is_some(), "fakehub's stack reply lacks {k}");
    }
}

#[test]
fn a_pr_in_a_native_stack_parses_with_its_short_stack_field() {
    // recorded: bdelanghe/cake #3, the top of native Stack #4; its `stack` is {base, id, number,
    // position, size}, and the base's sha may be null
    let v = golden("github/cake/pulls-3-stacked.json");
    assert_eq!(v["stack"]["position"], 2);
    assert!(v["stack"]["base"]["sha"].is_null());
    let pr = Pr::from_github(&v).unwrap();
    assert_eq!(pr.number, 3);
}

/// The goldens are not decoration: a recorded reply whose shape drifts (a field renamed, a required
/// one gone, a type changed) fails to parse. Each mutation of a real recorded PR must be refused.
#[test]
fn a_recorded_reply_that_drifts_is_refused() {
    let good = golden("github/cake/pulls-3-stacked.json");
    assert!(Pr::from_github(&good).is_ok());
    let drift = |f: &dyn Fn(&mut Value)| {
        let mut v = good.clone();
        f(&mut v);
        Pr::from_github(&v)
    };
    // renamed: `number` -> `num`
    assert!(
        drift(&|v| {
            let n = v.as_object_mut().unwrap().remove("number").unwrap();
            v["num"] = n;
        })
        .is_err()
    );
    // a required field gone: `head`
    assert!(
        drift(&|v| {
            v.as_object_mut().unwrap().remove("head");
        })
        .is_err()
    );
    // a type changed: `draft` as a string
    assert!(drift(&|v| v["draft"] = json!("false")).is_err());
    // the stack's base ref gone (required by the description)
    assert!(
        drift(&|v| {
            v["stack"]["base"].as_object_mut().unwrap().remove("ref");
        })
        .is_err()
    );
}

/// A PR armed with auto-merge by an App carries `auto_merge` with a null commit_message and
/// commit_title (measured 2026-10-29); it must still parse.
#[test]
fn a_pr_armed_with_auto_merge_and_no_message_parses() {
    let mut v = golden("github/cake/pulls-3-stacked.json");
    v["auto_merge"] = json!({
        "enabled_by": v["user"].clone(),
        "merge_method": "squash",
        "commit_title": null,
        "commit_message": null,
    });
    assert!(Pr::from_github(&v).is_ok());
}
