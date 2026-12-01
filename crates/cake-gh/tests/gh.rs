//! `--github api`: real GitHub over HTTPS, from Rust, no `gh` process. These run against a local
//! loopback server that answers as the GitHub API does; nothing reaches GitHub.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use cake_gh::Request;
use cake_gh::client::{send_with_token, token_from};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    }
}

/// A loopback server answering every request with `reply(seen) = (status line, extra headers,
/// body)`; returns its root URL and the requests it saw.
fn server(
    reply: impl Fn(&Seen) -> (&'static str, Vec<String>, String) + Send + 'static,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let seen_log = log.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let mut raw = vec![];
            let mut buf = [0u8; 4096];
            let (head_end, len) = loop {
                let n = s.read(&mut buf).unwrap();
                raw.extend_from_slice(&buf[..n]);
                if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..i]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (i + 4, len);
                }
                if n == 0 {
                    break (raw.len(), 0);
                }
            };
            while raw.len() < head_end + len {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
            let mut lines = head.lines();
            let mut first = lines.next().unwrap_or("").split_whitespace();
            let seen = Seen {
                method: first.next().unwrap_or("").into(),
                path: first.next().unwrap_or("").into(),
                headers: lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().into(), v.trim().into()))
                    .collect(),
                body: String::from_utf8_lossy(&raw[head_end..]).to_string(),
            };
            let (status, extra, body) = reply(&seen);
            seen_log.lock().unwrap().push(seen);
            let mut out = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for h in extra {
                out += &format!("{h}\r\n");
            }
            out += "\r\n";
            out += &body;
            let _ = s.write_all(out.as_bytes());
        }
    });
    (url, log)
}

fn req(method: &str, path: &str, body: Value) -> Request {
    Request {
        method: method.into(),
        path: path.into(),
        body,
        slice: None,
    }
}

const TOKEN: &str = "ghp_secret_token_value";

#[test]
fn a_rest_post_carries_its_json_body_the_token_and_the_api_headers_and_a_201_is_returned() {
    let (url, log) = server(|_| {
        (
            "201 Created",
            vec!["Content-Type: application/json".into()],
            r#"{"number":7}"#.into(),
        )
    });
    let (st, v) = send_with_token(
        &url,
        TOKEN,
        &req("POST", "/repos/o/r/pulls", json!({"head": "h", "base": "main"})),
    )
    .unwrap();
    assert_eq!((st, &v["number"]), (201, &json!(7)));
    let s = log.lock().unwrap()[0].clone();
    assert_eq!((s.method.as_str(), s.path.as_str()), ("POST", "/repos/o/r/pulls"));
    assert_eq!(s.header("authorization"), Some(&*format!("Bearer {TOKEN}")));
    assert_eq!(s.header("accept"), Some("application/vnd.github+json"));
    assert_eq!(s.header("x-github-api-version"), Some("2022-11-28"));
    assert_eq!(s.header("content-type"), Some("application/json"));
    assert_eq!(serde_json::from_str::<Value>(&s.body).unwrap()["head"], "h");
}

#[test]
fn a_get_has_no_body_and_keeps_its_query_and_graphql_posts_to_the_graphql_root() {
    let (url, log) = server(|_| ("200 OK", vec![], r#"{"data":{}}"#.into()));
    send_with_token(&url, TOKEN, &req("GET", "/repos/o/r/stacks?pull_request=1", Value::Null))
        .unwrap();
    send_with_token(&url, TOKEN, &req("POST", "/graphql", json!({"query": "q"}))).unwrap();
    let l = log.lock().unwrap();
    assert_eq!(l[0].path, "/repos/o/r/stacks?pull_request=1");
    assert!(l[0].body.is_empty() && l[0].header("content-type").is_none());
    assert_eq!((l[1].method.as_str(), l[1].path.as_str()), ("POST", "/graphql"));
    assert_eq!(l[1].body, r#"{"query":"q"}"#);
}

#[test]
fn a_204_with_no_body_is_null() {
    let (url, _) = server(|_| ("204 No Content", vec![], String::new()));
    let (st, v) = send_with_token(&url, TOKEN, &req("DELETE", "/repos/o/r/x", Value::Null)).unwrap();
    assert_eq!((st, v), (204, Value::Null));
}

#[test]
fn a_404_and_a_422_are_answers_with_their_bodies_not_errors() {
    let (url, _) = server(|s| {
        if s.path.contains("missing") {
            ("404 Not Found", vec![], r#"{"message":"Branch not found"}"#.into())
        } else {
            (
                "422 Unprocessable Entity",
                vec![],
                r#"{"message":"Validation Failed","errors":[{"field":"head"}]}"#.into(),
            )
        }
    });
    let (st, v) =
        send_with_token(&url, TOKEN, &req("GET", "/repos/o/r/branches/missing", Value::Null))
            .unwrap();
    assert_eq!((st, v["message"].as_str()), (404, Some("Branch not found")));
    let (st, v) =
        send_with_token(&url, TOKEN, &req("POST", "/repos/o/r/pulls", json!({"head": "x"})))
            .unwrap();
    assert_eq!((st, v["message"].as_str()), (422, Some("Validation Failed")));
    assert_eq!(v["errors"][0]["field"], "head");
}

#[test]
fn a_non_json_body_is_null_with_its_status() {
    let (url, _) = server(|_| ("502 Bad Gateway", vec![], "<html>bad</html>".into()));
    let (st, v) = send_with_token(&url, TOKEN, &req("GET", "/user", Value::Null)).unwrap();
    assert_eq!((st, v), (502, Value::Null));
}

#[test]
fn a_redirect_is_followed() {
    let (url, log) = server(|s| {
        if s.path == "/old" {
            ("301 Moved Permanently", vec!["Location: /new".into()], String::new())
        } else {
            ("200 OK", vec![], r#"{"ok":true}"#.into())
        }
    });
    let (st, v) = send_with_token(&url, TOKEN, &req("GET", "/old", Value::Null)).unwrap();
    assert_eq!((st, &v["ok"]), (200, &json!(true)));
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[test]
fn callers_page_by_hand_so_page_parameters_pass_through_untouched() {
    let (url, log) = server(|_| ("200 OK", vec![], "[]".into()));
    send_with_token(&url, TOKEN, &req("GET", "/repos/o/r/pulls?state=open&per_page=100&page=2", Value::Null))
        .unwrap();
    assert_eq!(
        log.lock().unwrap()[0].path,
        "/repos/o/r/pulls?state=open&per_page=100&page=2"
    );
}

#[test]
fn a_transport_error_never_contains_the_token() {
    // nothing listens on this port: the connect fails
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let e = send_with_token(&url, TOKEN, &req("GET", &format!("/x/{TOKEN}"), Value::Null))
        .unwrap_err();
    let msg = format!("{e:?} {e}");
    assert!(!msg.contains(TOKEN), "{msg}");
    assert!(msg.contains("***"), "{msg}");
}

#[test]
fn the_token_is_gh_token_then_github_token_from_the_environment_only() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    };
    assert_eq!(token_from(env(&[("GH_TOKEN", "a"), ("GITHUB_TOKEN", "b")])).unwrap(), "a");
    assert_eq!(token_from(env(&[("GITHUB_TOKEN", "b")])).unwrap(), "b");
    assert_eq!(token_from(env(&[("GH_TOKEN", "  "), ("GITHUB_TOKEN", "b")])).unwrap(), "b");
    let e = token_from(env(&[])).unwrap_err().to_string();
    assert!(e.contains("GH_TOKEN") && e.contains("GITHUB_TOKEN"), "{e}");
}
