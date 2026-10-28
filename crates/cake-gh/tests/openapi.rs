//! The GitHub shapes, checked against what GitHub publishes and what it really answered. Nothing
//! under tests/golden is written by hand: `openapi/` is an extract of github/rest-api-description,
//! `github/` holds recorded responses (see tests/golden/RECORD.sh).

use std::path::PathBuf;

use cake_core::cut::Cut;
use cake_gh::{Fake, Pr, Request, Stack, plan_pr, substitute};
use serde_json::{Value, json};

fn golden(rel: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(rel);
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p:?}: {e}")))
        .unwrap()
}

fn spec() -> Value {
    golden("openapi/pulls-and-stacks.json")
}

/// The operation for `method path` (path may carry a query), or why there is none.
fn operation<'a>(spec: &'a Value, method: &str, path: &str) -> Result<&'a Value, String> {
    let path = path.split('?').next().unwrap();
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    for (tmpl, ops) in spec["paths"].as_object().unwrap() {
        let t: Vec<&str> = tmpl.trim_matches('/').split('/').collect();
        let fits = t.len() == segs.len()
            && t.iter().zip(&segs).all(|(t, s)| {
                if t.starts_with('{') {
                    // an integer path parameter must be digits
                    !matches!(*t, "{pull_number}" | "{stack_number}")
                        || s.bytes().all(|b| b.is_ascii_digit())
                } else {
                    t == s
                }
            });
        if fits {
            return ops
                .get(method.to_ascii_lowercase())
                .ok_or_else(|| format!("{tmpl} has no {method}"));
        }
    }
    Err(format!("no published path for {path}"))
}

fn type_ok(schema: &Value, v: &Value) -> Result<(), String> {
    let ok = match schema["type"].as_str() {
        Some("string") => v.is_string() || (schema["nullable"] == true && v.is_null()),
        Some("integer") => v.is_u64() || v.is_i64(),
        Some("boolean") => v.is_boolean(),
        Some("array") => {
            let a = v.as_array().ok_or("not an array")?;
            if let Some(min) = schema["minItems"].as_u64()
                && (a.len() as u64) < min
            {
                return Err(format!("{} items, minItems {min}", a.len()));
            }
            if let Some(max) = schema["maxItems"].as_u64()
                && (a.len() as u64) > max
            {
                return Err(format!("{} items, maxItems {max}", a.len()));
            }
            for x in a {
                type_ok(&schema["items"], x)?;
            }
            true
        }
        Some("object") | None => true,
        Some(t) => return Err(format!("type {t} not checked here")),
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{v} is not a {}", schema["type"]))
    }
}

/// `req` against the published description: the route exists, the body has every required field,
/// no field the description does not name, and each field's type and array bounds.
fn conforms(spec: &Value, req: &Request) -> Result<(), String> {
    let op = operation(spec, &req.method, &req.path)?;
    let schema = &op["requestBody"];
    if schema.is_null() {
        return if req.body.is_null() || req.body == json!({}) {
            Ok(())
        } else {
            Err(format!(
                "{} takes no body, got {}",
                op["operationId"], req.body
            ))
        };
    }
    let body = req.body.as_object().ok_or("body is not an object")?;
    for r in schema["required"].as_array().into_iter().flatten() {
        if !body.contains_key(r.as_str().unwrap()) {
            return Err(format!("{}: {r} is required", op["operationId"]));
        }
    }
    for (k, v) in body {
        let prop = &schema["properties"][k];
        if prop.is_null() {
            return Err(format!("{}: no property {k}", op["operationId"]));
        }
        type_ok(prop, v).map_err(|e| format!("{}: {k}: {e}", op["operationId"]))?;
    }
    Ok(())
}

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

/// The toolpath stack as GitHub reported it (GET pulls?head=... per branch, recorded 2026-10-28).
fn toolpath_open_stack() -> Vec<Pr> {
    [
        "pr-01-convo-breakdowns",
        "pr-02-goldens-core",
        "pr-06-resume-fixes",
        "pr-07-insta-goldens",
        "pr-08-resume-opencode",
        "pr-09-antigravity-format",
        "pr-10-opencode-session-ids",
        "pr-11-harness-formats",
        "pr-12-goldens-all-harnesses",
        "pr-13-webmock",
        "pr-14-claims-audit",
        "pr-15-no-secrets",
    ]
    .iter()
    .map(|b| {
        let v = golden(&format!("github/toolpath/pulls-head-{b}.json"));
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 1, "{b}: one open PR per head");
        Pr::from_github(&list[0]).unwrap()
    })
    .collect()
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
