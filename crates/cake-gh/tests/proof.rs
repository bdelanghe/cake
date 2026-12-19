use cake_core::change::{Outside, Proof};
use cake_gh::proof::{
    Commit, PullCommits, TYPE_CONTEXT, Tree, Type, head_slice, prove, query, read, slice_of, status, status_type, verdict,
    verdict_tree, verdict_type,
};
use serde_json::json;

fn commit(oid: &str, message: &str, github_reports_signed: bool) -> Commit {
    Commit { oid: oid.into(), message: message.into(), github_reports_signed, tree: format!("t-{oid}") }
}

fn pull(commits: Vec<Commit>) -> PullCommits {
    let total = commits.len() as u64;
    PullCommits { head: "h".repeat(40), commits, total }
}

#[test]
fn a_slice_is_named_by_one_trailer_in_the_last_paragraph() {
    assert_eq!(slice_of("cake: a thing\n\nWhy.\n\nCake-Slice: pr/core\n").as_deref(), Some("pr/core"));
    assert_eq!(slice_of("a\n\nCake-Slice: x\nLand-chain: praxis").as_deref(), Some("x"));
    assert_eq!(slice_of("a\n\ncake-slice:  x  ").as_deref(), Some("x"), "the key in any case");
    assert_eq!(slice_of("a\n\nCake-Slice: x\nCake-Slice: y"), None, "two slices");
    assert_eq!(slice_of("a\n\nCake-Slice:"), None, "an empty id");
    assert_eq!(slice_of("a\n\nCake-Slice: x y"), None, "an id of two words");
    assert_eq!(slice_of("Cake-Slice: x"), None, "a subject is not a trailer");
    assert_eq!(slice_of("a\n\nCake-Slice: x\n\nmore prose"), None, "not in the last paragraph");
    assert_eq!(slice_of("a\n\nno trailer here"), None);
}

#[test]
fn it_passes_when_every_commit_names_its_slice_signed_or_not() {
    let good = "a\n\nCake-Slice: s";
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, true)]));
    assert_eq!((st, d.as_str()), ("success", "its commit names its slice (GitHub reports it signed)"));
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, true), commit("bbbbbbbb2", good, true)]));
    assert_eq!((st, d.as_str()), ("success", "all 2 commits name their slice (GitHub reports all signed)"));

    // a slice's commits are unsigned on purpose (docs/signing.md): that alone passes
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, false)]));
    assert_eq!(
        (st, d.as_str()),
        ("success", "its commit names its slice (GitHub reports it unsigned; signed when it lands)")
    );
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, true), commit("bbbbbbbb2", good, false)]));
    assert_eq!(
        (st, d.as_str()),
        ("success", "all 2 commits name their slice (GitHub reports 1 signed; signed when it lands)")
    );

    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", "a", true)]));
    assert_eq!((st, d.as_str()), ("failure", "aaaaaaa names no one slice (Cake-Slice)"));
    let (st, d) = verdict(&pull(vec![
        commit("aaaaaaaa1", good, true),
        commit("bbbbbbbb2", "b", false),
        commit("cccccccc3", "c", false),
    ]));
    assert_eq!(st, "failure");
    assert_eq!(d, "bbbbbbb names no one slice (Cake-Slice); 2 of 3 commits fail");
    assert!(d.chars().count() <= 140);
}

#[test]
fn no_commits_or_more_than_one_read_holds_is_not_proven() {
    assert_eq!(verdict(&pull(vec![])).0, "failure");
    let mut p = pull(vec![commit("a", "a\n\nCake-Slice: s", true)]);
    p.total = 101;
    let (st, d) = verdict(&p);
    assert_eq!((st, d.as_str()), ("failure", "101 commits: cake proves at most 100"));
}

#[test]
fn the_read_and_the_status_are_the_requests_github_takes() {
    let q = query("bdelanghe/cake", 7).unwrap();
    assert_eq!((q.method.as_str(), q.path.as_str()), ("POST", "/graphql"));
    assert_eq!(q.body["variables"], json!({"owner": "bdelanghe", "name": "cake", "number": 7}));
    assert!(q.body["query"].as_str().unwrap().contains("signature { isValid }"));
    assert!(query("no-slash", 1).is_err());

    let s = status("o/r", "abc", "success", "fine");
    assert_eq!((s.method.as_str(), s.path.as_str()), ("POST", "/repos/o/r/statuses/abc"));
    assert_eq!(s.body, json!({"state": "success", "context": "cake/slice", "description": "fine"}));
}

#[test]
fn a_reply_is_read_and_proven_against_its_head() {
    let reply = json!({"data": {"repository": {"pullRequest": {
        "headRefOid": "f00d",
        "commits": {"totalCount": 2, "nodes": [
            {"commit": {"oid": "1111111a", "message": "a\n\nCake-Slice: s", "signature": {"isValid": true}}},
            {"commit": {"oid": "2222222b", "message": "b\n\nno trailer", "signature": null}},
        ]},
    }}}});
    let p = read(&reply).unwrap();
    assert_eq!((p.head.as_str(), p.total, p.commits.len()), ("f00d", 2, 2));
    assert!(!p.commits[1].github_reports_signed, "no signature is not reported signed");

    let mut sent = vec![];
    let (_, r) = prove(
        &mut |q| {
            sent.push(q.clone());
            Ok((200, reply.clone()))
        },
        "o/r",
        3,
        &mut |_, _, _| panic!("a head that names no slice has no tree to check"),
    )
    .unwrap();
    assert_eq!(sent.len(), 1, "one read");
    assert_eq!(r.path, "/repos/o/r/statuses/f00d");
    assert_eq!(r.body["state"], "failure");
    assert_eq!(r.body["description"], "2222222 names no one slice (Cake-Slice)");

    assert!(read(&json!({"errors": [{"message": "no"}]})).is_err());
    assert!(read(&json!({"data": {"repository": {"pullRequest": null}}})).is_err());
}

#[test]
fn the_heads_tree_must_be_the_slice_the_plan_bakes() {
    let good = "feat: x\n\nCake-Slice: x";
    let mut p = pull(vec![commit("aaaaaaaa1", good, false)]);
    assert_eq!(head_slice(&p), None, "only the head commit's trailer picks the slice");
    p.head = "aaaaaaaa1".into();
    assert_eq!(head_slice(&p), Some(("x".into(), "t-aaaaaaaa1".into())));
    let wip = "0123456789abcdef0123456789abcdef01234567".to_string();

    let (st, d) = verdict_tree(&p, Some(&Tree::Same { slice: "x".into(), wip: wip.clone() }));
    assert_eq!(st, "success", "{d}");
    assert!(d.starts_with("tree is slice x at wip 0123456;"), "{d}");

    let paths = vec!["a.rs".into(), "b.rs".into(), "c.rs".into(), "d.rs".into()];
    let (st, d) = verdict_tree(&p, Some(&Tree::Differs { slice: "x".into(), wip: wip.clone(), paths }));
    assert_eq!((st, d.as_str()), ("failure", "tree is not slice x at wip 0123456: a.rs, b.rs (+2 more)"));

    let (st, d) = verdict_tree(&p, Some(&Tree::NotPlanned { slice: "x".into(), wip: wip.clone() }));
    assert_eq!((st, d.as_str()), ("failure", "names slice x, which the plan at wip 0123456 does not have"));

    // a trailer failure is said first, whatever the tree
    let bad = pull(vec![commit("aaaaaaaa1", "no trailer", true)]);
    assert_eq!(verdict_tree(&bad, None).1, "aaaaaaa names no one slice (Cake-Slice)");

    // prove hands the head's slice and tree to the check, and its answer decides
    let reply = json!({"data": {"repository": {"pullRequest": {
        "headRefOid": "f00d",
        "commits": {"totalCount": 1, "nodes": [
            {"commit": {"oid": "f00d", "message": good, "tree": {"oid": "beef"}, "signature": null}},
        ]},
    }}}});
    let mut asked = vec![];
    let (_, r) = prove(&mut |_| Ok((200, reply.clone())), "o/r", 3, &mut |s, t, h| {
        asked.push((s.to_string(), t.to_string(), h.to_string()));
        Ok(Tree::Differs { slice: s.into(), wip: wip.clone(), paths: vec!["a.rs".into()] })
    })
    .unwrap();
    assert_eq!(asked, [("x".to_string(), "beef".to_string(), "f00d".to_string())]);
    assert_eq!(r.body["state"], "failure");
    assert_eq!(r.body["description"], "tree is not slice x at wip 0123456: a.rs");
}

#[test]
fn cake_type_starts_from_the_claim_and_only_a_static_proof_succeeds_or_fails() {
    let claimed = |change: &str, proof: Option<Proof>| Type::Claimed { change: change.into(), proof };
    let v = |t: Type| verdict_type(&t);
    assert_eq!(v(claimed("docs", Some(Proof::Holds { lines: 3 }))), ("success", "claimed docs holds".into()));
    assert_eq!(
        v(claimed(
            "test",
            Some(Proof::Outside(vec![Outside {
                of: "change.test".into(),
                count: 3,
                runs: vec!["src/pay.rs:+40-42".into()],
            }]))
        )),
        ("failure", "claimed test, but 3 lines are outside change.test: src/pay.rs:+40-42".into())
    );
    // runs are not built: a claim proven by runs is pending, never success
    assert_eq!(v(claimed("refactor", None)), ("pending", "claimed refactor; runs not built yet".into()));
    // no claim is pending whatever the diff looks like: the diff never supplies the type
    assert_eq!(
        v(Type::NoClaim { intent: "3fa9c1d2deadbeef".into() }),
        ("pending", "no change: claim on intent 3fa9c1d2".into())
    );
    assert_eq!(v(claimed("docs", Some(Proof::Undeclared { domain: "change.docs".into() }))).0, "pending");
    assert_eq!(v(claimed("docs", Some(Proof::Empty))).0, "pending");
    assert_eq!(v(Type::Unread("its head names no one slice".into())).0, "pending");
    assert_eq!(
        v(Type::Unchecked { change: "docs".into(), why: "the head is not the baked slice".into() }),
        ("pending", "claimed docs; not checked: the head is not the baked slice".into())
    );

    // a long list is cut to GitHub's 140 characters
    let many = (1..=40).map(|i| format!("src/file{i}.rs:+{i}")).collect::<Vec<_>>();
    let (st, d) = v(claimed(
        "docs",
        Some(Proof::Outside(vec![
            Outside { of: "subject pay".into(), count: 1, runs: vec!["a.rs:+1".into()] },
            Outside { of: "change.docs".into(), count: 40, runs: many },
        ])),
    ));
    assert_eq!(st, "failure");
    assert!(d.starts_with("claimed docs, but 1 line is outside subject pay: a.rs:+1; 40 lines are outside change.docs"), "{d}");
    assert!(d.chars().count() <= 140);

    let r = status_type("o/r", "abc", &claimed("docs", Some(Proof::Holds { lines: 1 })));
    assert_eq!(r.path, "/repos/o/r/statuses/abc");
    assert_eq!(r.body["context"], TYPE_CONTEXT);
    assert_eq!(r.body["state"], "success");
}
