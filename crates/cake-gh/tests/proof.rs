use cake_gh::proof::{Commit, PullCommits, prove, query, read, slice_of, status, verdict};
use serde_json::json;

fn commit(oid: &str, message: &str, verified: bool) -> Commit {
    Commit { oid: oid.into(), message: message.into(), verified }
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
    assert_eq!((st, d.as_str()), ("success", "its commit names its slice (signed)"));
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, true), commit("bbbbbbbb2", good, true)]));
    assert_eq!((st, d.as_str()), ("success", "all 2 commits name their slice (all signed)"));

    // a slice's commits are unsigned on purpose (docs/signing.md): that alone passes
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, false)]));
    assert_eq!(
        (st, d.as_str()),
        ("success", "its commit names its slice (unsigned; signed when it lands)")
    );
    let (st, d) = verdict(&pull(vec![commit("aaaaaaaa1", good, true), commit("bbbbbbbb2", good, false)]));
    assert_eq!(
        (st, d.as_str()),
        ("success", "all 2 commits name their slice (1 signed; signed when it lands)")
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
    assert!(!p.commits[1].verified, "no signature is not verified");

    let mut sent = vec![];
    let (_, r) = prove(
        &mut |q| {
            sent.push(q.clone());
            Ok((200, reply.clone()))
        },
        "o/r",
        3,
    )
    .unwrap();
    assert_eq!(sent.len(), 1, "one read");
    assert_eq!(r.path, "/repos/o/r/statuses/f00d");
    assert_eq!(r.body["state"], "failure");
    assert_eq!(r.body["description"], "2222222 names no one slice (Cake-Slice)");

    assert!(read(&json!({"errors": [{"message": "no"}]})).is_err());
    assert!(read(&json!({"data": {"repository": {"pullRequest": null}}})).is_err());
}
