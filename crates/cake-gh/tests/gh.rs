//! The GitHub-shaped client: unauthenticated requests to a proxy (here a loopback server that
//! answers as the GitHub API does); nothing reaches GitHub and cake sends no credential.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use cake_gh::Request;
use cake_gh::client::{graphql_url, root_for, send_to};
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

/// Nothing credential-like leaves cake: no `Authorization`, no token-ish header.
fn assert_unauthenticated(s: &Seen) {
    for (k, _) in &s.headers {
        let k = k.to_ascii_lowercase();
        assert!(
            !(k == "authorization" || k == "proxy-authorization" || k.contains("token") || k.contains("api-key") || k == "cookie"),
            "a credential-like header left cake: {k}"
        );
    }
}

fn send(url: &str, r: &Request) -> anyhow::Result<(u16, Value)> {
    send_to(url, r)
}

#[test]
fn a_rest_post_carries_its_json_body_and_the_api_headers_and_no_credential() {
    let (url, log) = server(|_| {
        (
            "201 Created",
            vec!["Content-Type: application/json".into()],
            r#"{"number":7}"#.into(),
        )
    });
    let (st, v) = send(
        &url,
        &req("POST", "/repos/o/r/pulls", json!({"head": "h", "base": "main"})),
    )
    .unwrap();
    assert_eq!((st, &v["number"]), (201, &json!(7)));
    let s = log.lock().unwrap()[0].clone();
    assert_eq!((s.method.as_str(), s.path.as_str()), ("POST", "/repos/o/r/pulls"));
    assert_eq!(s.header("accept"), Some("application/vnd.github+json"));
    assert_eq!(s.header("x-github-api-version"), Some("2022-11-28"));
    assert_eq!(s.header("content-type"), Some("application/json"));
    assert_eq!(serde_json::from_str::<Value>(&s.body).unwrap()["head"], "h");
    assert_unauthenticated(&s);
}

#[test]
fn a_get_has_no_body_and_keeps_its_query_and_graphql_posts_to_the_graphql_root() {
    let (url, log) = server(|_| ("200 OK", vec![], r#"{"data":{}}"#.into()));
    send(&url, &req("GET", "/repos/o/r/stacks?pull_request=1", Value::Null)).unwrap();
    send(&url, &req("POST", "/graphql", json!({"query": "q"}))).unwrap();
    let l = log.lock().unwrap();
    assert_eq!(l[0].path, "/repos/o/r/stacks?pull_request=1");
    assert!(l[0].body.is_empty() && l[0].header("content-type").is_none());
    assert_eq!((l[1].method.as_str(), l[1].path.as_str()), ("POST", "/graphql"));
    assert_eq!(l[1].body, r#"{"query":"q"}"#);
    l.iter().for_each(assert_unauthenticated);
}

#[test]
fn a_204_with_no_body_is_null() {
    let (url, _) = server(|_| ("204 No Content", vec![], String::new()));
    let (st, v) = send(&url, &req("DELETE", "/repos/o/r/x", Value::Null)).unwrap();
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
    let (st, v) = send(&url, &req("GET", "/repos/o/r/branches/missing", Value::Null)).unwrap();
    assert_eq!((st, v["message"].as_str()), (404, Some("Branch not found")));
    let (st, v) = send(&url, &req("POST", "/repos/o/r/pulls", json!({"head": "x"}))).unwrap();
    assert_eq!((st, v["message"].as_str()), (422, Some("Validation Failed")));
    assert_eq!(v["errors"][0]["field"], "head");
}

#[test]
fn a_non_json_body_is_null_with_its_status() {
    let (url, _) = server(|_| ("502 Bad Gateway", vec![], "<html>bad</html>".into()));
    let (st, v) = send(&url, &req("GET", "/user", Value::Null)).unwrap();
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
    let (st, v) = send(&url, &req("GET", "/old", Value::Null)).unwrap();
    assert_eq!((st, &v["ok"]), (200, &json!(true)));
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[test]
fn callers_page_by_hand_so_page_parameters_pass_through_untouched() {
    let (url, log) = server(|_| ("200 OK", vec![], "[]".into()));
    send(&url, &req("GET", "/repos/o/r/pulls?state=open&per_page=100&page=2", Value::Null))
        .unwrap();
    assert_eq!(
        log.lock().unwrap()[0].path,
        "/repos/o/r/pulls?state=open&per_page=100&page=2"
    );
}

#[test]
fn the_proxy_is_the_flag_then_the_environment_and_there_is_no_default() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    };
    // a URL spelling is used as given (trailing slash trimmed)
    assert_eq!(root_for("http://127.0.0.1:9/", None, env(&[])).unwrap(), "http://127.0.0.1:9");
    assert_eq!(root_for("https://proxy.example/api/v3", None, env(&[])).unwrap(), "https://proxy.example/api/v3");
    // api / gh / nothing: the flag, then CAKE_GITHUB_API
    let pairs = &[("CAKE_GITHUB_API", "https://env.example")];
    assert_eq!(root_for("api", Some("https://flag.example"), env(pairs)).unwrap(), "https://flag.example");
    assert_eq!(root_for("gh", None, env(pairs)).unwrap(), "https://env.example");
    assert_eq!(root_for("", None, env(pairs)).unwrap(), "https://env.example");
    // neither: an error naming the variable, never github.com
    let e = root_for("api", None, env(&[])).unwrap_err().to_string();
    assert!(e.contains("CAKE_GITHUB_API") && !e.contains("api.github.com"), "{e}");
    // plain http is for loopback only
    for bad in ["http://example.com:80", "ftp://127.0.0.1:1", "http://10.0.0.1:80"] {
        assert!(root_for(bad, None, env(&[])).is_err(), "{bad}");
    }
}

#[test]
fn an_enterprise_root_keeps_rest_under_api_v3_and_graphql_at_api_graphql() {
    assert_eq!(graphql_url("https://ghe.example/api/v3"), "https://ghe.example/api/graphql");
    assert_eq!(graphql_url("https://ghe.example/api/v3/"), "https://ghe.example/api/graphql");
    assert_eq!(graphql_url("https://proxy.example"), "https://proxy.example/graphql");
    // REST joins under the root: /api/v3 stays in front of the path
    let (url, log) = server(|_| ("200 OK", vec![], "{}".into()));
    send(&format!("{url}/api/v3"), &req("GET", "/repos/o/r", Value::Null)).unwrap();
    send(&format!("{url}/api/v3"), &req("POST", "/graphql", json!({}))).unwrap();
    let l = log.lock().unwrap();
    assert_eq!(l[0].path, "/api/v3/repos/o/r");
    assert_eq!(l[1].path, "/api/graphql");
}

#[test]
fn a_transport_error_names_the_request_and_nothing_else() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    let e = send(&url, &req("GET", "/x", Value::Null)).unwrap_err().to_string();
    assert!(e.starts_with("GET /x:"), "{e}");
}
