//! fakehub over real HTTP on loopback. Run with `--features fake`.
#![cfg(feature = "fake")]

use std::sync::{Arc, Mutex};

use cake_core::cut::Cut;
use cake_gh::{Fake, fakehub, plan_pr};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// One HTTP/1.1 request, `Connection: close`; returns (status, JSON body).
async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: fakehub\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let status: u16 = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn start() -> (std::net::SocketAddr, Arc<Mutex<Fake>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let fake = Arc::new(Mutex::new(Fake::default()));
    tokio::spawn(fakehub::serve(l, fake.clone()));
    (addr, fake)
}

#[tokio::test]
async fn the_dry_run_plan_served_over_http_makes_stack_1_of_prs_1_2_3() {
    let (addr, fake) = start().await;
    let cut = Cut::parse(
        "[meta]\nbase='main'\n[[slice]]\nid='pr/1'\ntitle='a'\ntake=['x']\n[[slice]]\nid='pr/2'\ntitle='b'\ntake=['y']\n[[slice]]\nid='pr/3'\ntitle='c'\ntake=['z']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    let mut numbers = std::collections::BTreeMap::new();
    for r in plan_pr(&cut, "o/r").unwrap() {
        let mut body = r.body.clone();
        if let Some(list) = body.get_mut("pull_requests").and_then(Value::as_array_mut) {
            for item in list.iter_mut() {
                let id = item["$pr"].as_str().unwrap().to_string();
                *item = json!(numbers[&id]);
            }
        }
        // a request about a PR not made yet names it `{pr:<slice>}` in its path (the cake label)
        let made: Vec<(String, u64)> = numbers.iter().map(|(k, v): (&String, &u64)| (k.clone(), *v)).collect();
        let path = cake_gh::substitute_path(&r.path, &made).unwrap();
        let (st, reply) = http(addr, &r.method, &path, Some(body)).await;
        assert!(st < 300, "{} {path} -> {st} {reply}", r.method);
        if let (Some(id), Some(n)) = (r.slice, reply["number"].as_u64()) {
            numbers.insert(id, n);
        }
    }
    let f = fake.lock().unwrap();
    assert_eq!(f.stacks().len(), 1);
    assert_eq!(f.stacks()[0].pull_requests, [1, 2, 3]);
}

#[tokio::test]
async fn user_login_and_unknown_routes_and_graphql_operations_are_answered_plainly() {
    let (addr, _) = start().await;
    let (st, body) = http(addr, "GET", "/user", None).await;
    assert_eq!(st, 200);
    assert!(body["login"].is_string(), "{body}");
    let (st, body) = http(addr, "GET", "/repos/o/r/commits/nope", None).await;
    assert_eq!(st, 404);
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("/repos/o/r/commits/nope")
    );
    let (st, body) = http(
        addr,
        "POST",
        "/graphql",
        Some(json!({"operationName": "PullRequestStack", "query": "query PullRequestStack { x }"})),
    )
    .await;
    assert_eq!(st, 200, "GraphQL reports errors in the body");
    assert!(
        body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("PullRequestStack"),
        "{body}"
    );
}

#[tokio::test]
async fn the_blocking_client_runs_a_plan_against_fakehub_over_loopback() {
    let (addr, fake) = start().await;
    let cut = Cut::parse(
        "[meta]\nbase='main'\n[[slice]]\nid='pr/1'\ntitle='a'\ntake=['x']\n[[slice]]\nid='pr/2'\ntitle='b'\ntake=['y']\n[fridge]\ntake=[]\n",
    )
    .unwrap();
    let reqs = plan_pr(&cut, "o/r").unwrap();
    let base = format!("http://{addr}");
    let made = tokio::task::spawn_blocking(move || cake_gh::client::run_plan(&base, &reqs))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(made, [("pr/1".to_string(), 1), ("pr/2".to_string(), 2)]);
    assert_eq!(fake.lock().unwrap().stacks()[0].pull_requests, [1, 2]);
}

#[test]
fn the_client_refuses_anything_but_loopback_http_and_sends_nothing() {
    let r = cake_gh::Request {
        method: "GET".into(),
        path: "/user".into(),
        body: serde_json::Value::Null,
        slice: None,
    };
    for url in [
        "https://api.github.com",
        "http://example.com",
        "http://127.0.0.1.evil.com:80",
        "ftp://127.0.0.1:1",
        "http://10.0.0.1:80",
    ] {
        let e = cake_gh::client::send(url, &r).unwrap_err().to_string();
        assert!(e.contains("loopback"), "{url}: {e}");
    }
}

/// `git_data::push_commit` over HTTP to fakehub: the wip moves to the one flattened commit by one
/// compare-and-swap, the old tip is kept on a pin ref, and a failed check sends nothing.
mod push_over_the_api {
    use super::*;
    use cake_gh::client::Client;
    use cake_gh::git_data::{CommitParts, Person, commit_id, push_commit};

    const TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    const OTHER_TREE: &str = "1111111111111111111111111111111111111111";
    const MAIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OLD_MAIN: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const LEASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const WIP: &str = "refs/heads/wip/bob";

    fn parts(parent: &str, tree: &str) -> CommitParts {
        let p = |d: &str| Person { name: "Bob".into(), email: "bob@example.com".into(), date: d.into() };
        CommitParts {
            tree: tree.into(),
            parents: vec![parent.into()],
            author: p("2026-12-15T10:00:00+01:00"),
            committer: p("2026-12-15T09:30:00-05:30"),
            message: "wip/bob: one commit on main\n\nCake-Stand-Source: bbbb\n".into(),
            signed: false,
            other_headers: vec![],
        }
    }

    async fn seeded() -> (std::net::SocketAddr, Arc<Mutex<Fake>>) {
        let (addr, fake) = start().await;
        {
            let mut f = fake.lock().unwrap();
            f.put_commit("o/r", OLD_MAIN, TREE, &[]);
            f.put_commit("o/r", MAIN, TREE, &[OLD_MAIN]);
            f.put_commit("o/r", LEASE, TREE, &[OLD_MAIN]);
            f.set_ref("o/r", "refs/heads/main", MAIN);
            f.set_ref("o/r", WIP, LEASE);
        }
        (addr, fake)
    }

    async fn push(addr: std::net::SocketAddr, branch: &str, lease: &str, tip: String, p: CommitParts) -> anyhow::Result<cake_gh::git_data::Pushed> {
        let (branch, lease) = (branch.to_string(), lease.to_string());
        tokio::task::spawn_blocking(move || {
            push_commit(&Client::ambient(&format!("http://{addr}")), "o/r", &branch, &lease, &tip, &p)
        })
        .await
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_flattened_commit_is_made_and_the_wip_swapped_onto_it() {
        let (addr, fake) = seeded().await;
        let p = parts(MAIN, TREE);
        let tip = commit_id(&p).unwrap();
        let done = push(addr, "wip/bob", LEASE, tip.clone(), p).await.unwrap();
        assert_eq!(done.kept, format!("refs/cake/pins/{LEASE}"));
        let f = fake.lock().unwrap();
        assert_eq!(f.ref_of("o/r", WIP).as_deref(), Some(tip.as_str()));
        assert_eq!(f.ref_of("o/r", &done.kept).as_deref(), Some(LEASE));
        assert_eq!(f.ref_of("o/r", "refs/heads/main").as_deref(), Some(MAIN));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_check_sends_nothing() {
        let (addr, fake) = seeded().await;
        let good = parts(MAIN, TREE);
        let tip = commit_id(&good).unwrap();
        let mut signed = good.clone();
        signed.signed = true;
        let cases: Vec<(&str, &str, String, CommitParts, &str)> = vec![
            ("wip/bob", LEASE, commit_id(&parts(OLD_MAIN, TREE)).unwrap(), parts(OLD_MAIN, TREE), "is not one commit on main"),
            ("wip/bob", LEASE, commit_id(&parts(MAIN, OTHER_TREE)).unwrap(), parts(MAIN, OTHER_TREE), "is not the lease"),
            ("wip/bob", MAIN, tip.clone(), good.clone(), "not the lease"),
            ("wip/bob", LEASE, tip.clone(), signed, "signed"),
            ("wip/bob", LEASE, LEASE.to_string(), good.clone(), "make"),
            ("main", LEASE, tip.clone(), good.clone(), "not a wip branch"),
        ];
        for (branch, lease, tip, p, why) in cases {
            let e = push(addr, branch, lease, tip, p).await.unwrap_err();
            assert!(format!("{e:#}").contains(why), "{why}: {e:#}");
            let f = fake.lock().unwrap();
            assert_eq!(f.ref_of("o/r", WIP).as_deref(), Some(LEASE), "{why}");
            assert_eq!(f.ref_of("o/r", &format!("refs/cake/pins/{LEASE}")), None, "{why}: nothing kept, nothing sent");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn update_refs_is_a_compare_and_swap() {
        let (addr, fake) = seeded().await;
        let q = "mutation($repositoryId: ID!, $refUpdates: [RefUpdate!]!) { updateRefs(input: {repositoryId: $repositoryId, refUpdates: $refUpdates}) { clientMutationId } }";
        let body = |before: &str| json!({ "query": q, "variables": { "repositoryId": "R_fakehub_o/r", "refUpdates": [{ "name": WIP, "beforeOid": before, "afterOid": MAIN, "force": true }] } });
        let (s, v) = http(addr, "POST", "/graphql", Some(body(MAIN))).await;
        assert_eq!(s, 200);
        assert!(v["errors"].is_array(), "{v}");
        assert_eq!(fake.lock().unwrap().ref_of("o/r", WIP).as_deref(), Some(LEASE));
        let (_, v) = http(addr, "POST", "/graphql", Some(body(LEASE))).await;
        assert!(v["errors"].is_null(), "{v}");
        assert_eq!(fake.lock().unwrap().ref_of("o/r", WIP).as_deref(), Some(MAIN));
    }
}
