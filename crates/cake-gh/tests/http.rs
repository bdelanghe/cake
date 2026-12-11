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
