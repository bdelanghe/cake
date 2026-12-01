//! One behavioural suite, run against every forge through `cake_forge::Forge` only, each against a
//! loopback server that answers as that forge does (no network). The servers are the same path
//! production uses: unauthenticated requests to a proxy at a base URL. Every request is recorded and
//! the suite asserts none carries a credential.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use cake_core::cut::Cut;
use cake_forge::{BranchLookup, Checks, Forge, Merge, Op, Ref, Unsupported, plan_create, plan_update, wants};
use cake_forges::{Choice, select};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// A loopback server: `handler(method, path_and_query, body) = (status, JSON)`.
fn serve(mut handler: impl FnMut(&str, &str, Value) -> (u16, Value) + Send + 'static) -> (String, Log) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let log: Log = Arc::new(Mutex::new(vec![]));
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
            let body: Value = serde_json::from_str(&seen.body).unwrap_or(Value::Null);
            let (status, reply) = handler(&seen.method, &seen.path, body);
            seen_log.lock().unwrap().push(seen);
            let text = if reply.is_null() { String::new() } else { reply.to_string() };
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                )
                .as_bytes(),
            );
        }
    });
    (url, log)
}

/// What the suite needs of a mock, whatever the forge.
trait Mock {
    fn forge(&self) -> Box<dyn Forge>;
    fn repo(&self) -> &'static str;
    /// an open change request on `head`; returns its number and head commit
    fn seed(&self, head: &str, base: &str, title: &str, body: &str, draft: bool) -> (u64, String);
    /// the checks on `sha`: (name, `success` | `failure` | `running`)
    fn set_checks(&self, sha: &str, checks: &[(&str, &str)]);
    fn approve(&self, number: u64);
    /// the branches the forge has: (name, commit)
    fn set_branch(&self, name: &str, commit: &str);
    fn requests(&self) -> Vec<Seen>;
    /// what this forge cannot do, by its own account
    fn supports_native_stacks(&self) -> bool;
    fn supports_bypass(&self) -> bool;
    fn can_rule_out_unsigned_rule(&self) -> bool;
}

// ---- GitHub: cake-gh's stateful fake behind the loopback server ----

struct GithubMock {
    url: String,
    log: Log,
    fake: Arc<Mutex<cake_gh::Fake>>,
    branches: Arc<Mutex<Vec<(String, String)>>>,
}

fn github() -> GithubMock {
    let fake = Arc::new(Mutex::new(cake_gh::Fake::default()));
    let branches: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let (f, b) = (fake.clone(), branches.clone());
    let (url, log) = serve(move |m, p, body| {
        let route = p.split('?').next().unwrap_or(p);
        if let Some(name) = route.strip_prefix("/repos/o/r/branches/") {
            return match b.lock().unwrap().iter().find(|(n, _)| n == name) {
                Some((_, c)) => (
                    200,
                    json!({"name": name, "commit": {"sha": c, "commit": {"tree": {"sha": "tree-of-".to_string() + c}}}}),
                ),
                None => (404, json!({"message": "Branch not found"})),
            };
        }
        if route.starts_with("/repos/o/r/compare/") {
            return (200, json!({"merge_base_commit": {"sha": "base0"}}));
        }
        if m == "POST" && route.ends_with("/comments") {
            return (201, json!({"id": 1}));
        }
        let r = f.lock().unwrap().handle(m, p, body);
        match r {
            // the fake leaves `completed_at` null; GitHub fills it for a completed run
            Ok((st, mut v)) if route.ends_with("/check-runs") => {
                for c in v["check_runs"].as_array_mut().into_iter().flatten() {
                    if c["status"] == "completed" {
                        c["completed_at"] = json!("2026-11-30T00:00:00Z");
                    }
                }
                // and it filters by `check_name`, which the fake ignores
                if let Some(name) = p.split("check_name=").nth(1) {
                    let name = name.split('&').next().unwrap_or("").to_string();
                    if let Some(a) = v["check_runs"].as_array_mut() {
                        a.retain(|c| c["name"] == name.as_str());
                    }
                }
                (st, v)
            }
            Ok(x) => x,
            Err(e) => (400, json!({"message": e.to_string()})),
        }
    });
    GithubMock { url, log, fake, branches }
}

impl Mock for GithubMock {
    fn forge(&self) -> Box<dyn Forge> {
        select(&Choice { forge: Some("github"), github: &self.url, ..Default::default() }).unwrap()
    }
    fn repo(&self) -> &'static str {
        "o/r"
    }
    fn seed(&self, head: &str, base: &str, title: &str, body: &str, draft: bool) -> (u64, String) {
        let (st, v) = self
            .fake
            .lock()
            .unwrap()
            .handle(
                "POST",
                "/repos/o/r/pulls",
                json!({"head": head, "base": base, "title": title, "body": body, "draft": draft}),
            )
            .unwrap();
        assert_eq!(st, 201);
        let n = v["number"].as_u64().unwrap();
        let sha = format!("{:040x}", 0xabc000 + n);
        self.fake.lock().unwrap().push_head(n, &sha);
        (n, sha)
    }
    fn set_checks(&self, sha: &str, checks: &[(&str, &str)]) {
        let runs: Vec<(&str, &str, Option<&str>)> = checks
            .iter()
            .map(|(n, s)| match *s {
                "running" => (*n, "in_progress", None),
                "failure" => (*n, "completed", Some("failure")),
                _ => (*n, "completed", Some("success")),
            })
            .collect();
        self.fake.lock().unwrap().set_checks(sha, &runs);
    }
    fn approve(&self, number: u64) {
        self.fake.lock().unwrap().set_reviews(number, &[("rev", "APPROVED")]);
    }
    fn set_branch(&self, name: &str, commit: &str) {
        self.branches.lock().unwrap().push((name.into(), commit.into()));
    }
    fn requests(&self) -> Vec<Seen> {
        self.log.lock().unwrap().clone()
    }
    fn supports_native_stacks(&self) -> bool {
        true
    }
    fn supports_bypass(&self) -> bool {
        true
    }
    fn can_rule_out_unsigned_rule(&self) -> bool {
        true
    }
}

// ---- GitLab: a small stateful mock of REST v4 ----

#[derive(Default)]
struct GitlabState {
    mrs: Vec<Value>,
    next: u64,
    /// sha -> jobs
    jobs: Vec<(String, Vec<Value>)>,
    approved: Vec<u64>,
    branches: Vec<(String, String)>,
}

struct GitlabMock {
    url: String,
    log: Log,
    st: Arc<Mutex<GitlabState>>,
}

fn unesc(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn gitlab() -> GitlabMock {
    let st = Arc::new(Mutex::new(GitlabState { next: 1, ..Default::default() }));
    let s2 = st.clone();
    let (url, log) = serve(move |m, p, body| {
        let mut st = s2.lock().unwrap();
        let (route, query) = p.split_once('?').unwrap_or((p, ""));
        let q = |k: &str| {
            query
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .find(|(key, _)| *key == k)
                .map(|(_, v)| unesc(v))
        };
        let Some(rest) = route.strip_prefix("/api/v4/projects/o%2Fr") else {
            return (404, json!({"message": "404 Project Not Found"}));
        };
        let segs: Vec<&str> = rest.trim_matches('/').split('/').collect();
        let draft_of = |t: &str| t.to_ascii_lowercase().starts_with("draft:");
        match (m, segs.as_slice()) {
            ("POST", ["merge_requests"]) => {
                let iid = st.next;
                st.next += 1;
                let title = body["title"].as_str().unwrap_or("").to_string();
                let mr = json!({
                    "iid": iid, "id": 1000 + iid, "source_branch": body["source_branch"], "target_branch": body["target_branch"],
                    "title": title, "description": body["description"], "draft": draft_of(&title), "state": "opened",
                    "labels": [], "assignees": [], "reviewers": [], "sha": format!("{:040x}", 0xabc000 + iid),
                });
                st.mrs.push(mr.clone());
                (201, mr)
            }
            ("GET", ["merge_requests"]) => {
                let head = q("source_branch").unwrap_or_default();
                let page: usize = q("page").and_then(|v| v.parse().ok()).unwrap_or(1);
                let list: Vec<Value> = st
                    .mrs
                    .iter()
                    .filter(|x| x["source_branch"] == head.as_str() && x["state"] == "opened")
                    .cloned()
                    .collect();
                (200, json!(if page == 1 { list } else { vec![] }))
            }
            ("GET", ["merge_requests", n]) => {
                let n: u64 = n.parse().unwrap();
                match st.mrs.iter().find(|x| x["iid"] == n) {
                    Some(x) => {
                        let mut x = x.clone();
                        x["detailed_merge_status"] = json!("mergeable");
                        x["has_conflicts"] = json!(false);
                        x["head_pipeline"] = json!({"id": 5});
                        (200, x)
                    }
                    None => (404, json!({"message": "404 Not found"})),
                }
            }
            ("PUT", ["merge_requests", n]) => {
                let n: u64 = n.parse().unwrap();
                let Some(x) = st.mrs.iter_mut().find(|x| x["iid"] == n) else {
                    return (404, json!({"message": "404 Not found"}));
                };
                for (k, v) in body.as_object().cloned().unwrap_or_default() {
                    match k.as_str() {
                        "labels" => {
                            let l: Vec<&str> = v.as_str().unwrap_or("").split(',').filter(|s| !s.is_empty()).collect();
                            x["labels"] = json!(l);
                        }
                        "title" => {
                            x["draft"] = json!(draft_of(v.as_str().unwrap_or("")));
                            x["title"] = v;
                        }
                        _ => x[k.as_str()] = v,
                    }
                }
                (200, x.clone())
            }
            ("POST", ["merge_requests", n, "notes"]) => {
                // quick actions: /assign @a, /assign_reviewer @r, /unassign @a, /unassign_reviewer @r
                let n: u64 = n.parse().unwrap();
                let text = body["body"].as_str().unwrap_or("").to_string();
                let mut words = text.split_whitespace();
                let action = words.next().unwrap_or("").trim_start_matches('/').to_string();
                let who: Vec<String> = words.map(|w| w.trim_start_matches('@').to_string()).collect();
                let Some(x) = st.mrs.iter_mut().find(|x| x["iid"] == n) else {
                    return (404, json!({"message": "404 Not found"}));
                };
                let (field, add) = match action.as_str() {
                    "assign" => ("assignees", true),
                    "unassign" => ("assignees", false),
                    "assign_reviewer" => ("reviewers", true),
                    "unassign_reviewer" => ("reviewers", false),
                    _ => return (201, json!({"id": 1, "body": text})),
                };
                let mut cur: Vec<String> = x[field]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|u| u["username"].as_str().map(String::from))
                    .collect();
                if add {
                    cur.extend(who);
                } else {
                    cur.retain(|u| !who.contains(u));
                }
                x[field] = json!(cur.iter().map(|u| json!({"username": u})).collect::<Vec<_>>());
                (201, json!({"id": 1, "body": text}))
            }
            ("PUT", ["merge_requests", n, "merge"]) => {
                let n: u64 = n.parse().unwrap();
                let Some(x) = st.mrs.iter_mut().find(|x| x["iid"] == n) else {
                    return (404, json!({"message": "404 Not found"}));
                };
                if body["sha"] != x["sha"] {
                    return (409, json!({"message": "SHA does not match HEAD of source branch"}));
                }
                x["state"] = json!("merged");
                x["merged_at"] = json!("2026-11-30T00:00:00Z");
                (200, x.clone())
            }
            ("GET", ["merge_requests", n, "approvals"]) => {
                let n: u64 = n.parse().unwrap();
                (200, json!({"approved": st.approved.contains(&n), "approvals_left": 0}))
            }
            ("GET", ["pipelines"]) => {
                let sha = q("sha").unwrap_or_default();
                let has = st.jobs.iter().any(|(s, _)| *s == sha);
                (200, if has { json!([{"id": 5, "sha": sha}]) } else { json!([]) })
            }
            ("GET", ["pipelines", _id, "jobs"]) => {
                // the one pipeline the mock knows: the last sha seeded
                let jobs = st.jobs.last().map(|(_, j)| j.clone()).unwrap_or_default();
                (200, json!(jobs))
            }
            ("GET", ["repository", "branches", name]) => {
                let name = unesc(name);
                match st.branches.iter().find(|(n, _)| *n == name) {
                    Some((_, c)) => (200, json!({"name": name, "commit": {"id": c}})),
                    None => (404, json!({"message": "404 Branch Not Found"})),
                }
            }
            ("GET", ["repository", "merge_base"]) => (200, json!({"id": "base0"})),
            ("GET", ["push_rule"]) => (404, json!({"message": "404 Not found"})),
            _ => (404, json!({"message": format!("mock: no route for {m} {p}")})),
        }
    });
    GitlabMock { url, log, st }
}

impl Mock for GitlabMock {
    fn forge(&self) -> Box<dyn Forge> {
        select(&Choice { forge: Some("gitlab"), gitlab_api: Some(&self.url), ..Default::default() }).unwrap()
    }
    fn repo(&self) -> &'static str {
        "o/r"
    }
    fn seed(&self, head: &str, base: &str, title: &str, body: &str, draft: bool) -> (u64, String) {
        let mut st = self.st.lock().unwrap();
        let iid = st.next;
        st.next += 1;
        let sha = format!("{:040x}", 0xabc000 + iid);
        let t = if draft { format!("Draft: {title}") } else { title.to_string() };
        st.mrs.push(json!({
            "iid": iid, "id": 1000 + iid, "source_branch": head, "target_branch": base, "title": t,
            "description": body, "draft": draft, "state": "opened", "labels": [], "assignees": [],
            "reviewers": [], "sha": sha,
        }));
        (iid, sha)
    }
    fn set_checks(&self, sha: &str, checks: &[(&str, &str)]) {
        let jobs = checks
            .iter()
            .map(|(n, s)| {
                let status = match *s {
                    "running" => "running",
                    "failure" => "failed",
                    _ => "success",
                };
                json!({"name": n, "status": status, "allow_failure": false, "finished_at": "2026-11-30T00:00:00Z", "web_url": "u"})
            })
            .collect();
        self.st.lock().unwrap().jobs.push((sha.into(), jobs));
    }
    fn approve(&self, number: u64) {
        self.st.lock().unwrap().approved.push(number);
    }
    fn set_branch(&self, name: &str, commit: &str) {
        self.st.lock().unwrap().branches.push((name.into(), commit.into()));
    }
    fn requests(&self) -> Vec<Seen> {
        self.log.lock().unwrap().clone()
    }
    fn supports_native_stacks(&self) -> bool {
        false
    }
    fn supports_bypass(&self) -> bool {
        false
    }
    fn can_rule_out_unsigned_rule(&self) -> bool {
        false
    }
}

// ---- the suite ----

fn cut() -> Cut {
    Cut::parse(
        "[meta]\nbase='main'\n[[slice]]\nid='a'\ntitle='one'\nlabels=['x']\nassignees=['octo']\nreviewers=['rev']\ndraft=true\ntake=['a.txt']\n[[slice]]\nid='b'\ntitle='two'\ntake=['b.txt']\n[fridge]\ntake=[]\n",
    )
    .unwrap()
}

fn is_unsupported(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Unsupported>().is_some()
}

fn suite(mock: &dyn Mock) {
    let forge = mock.forge();
    let repo = mock.repo();
    let caps = forge.capabilities();
    assert_eq!(caps.stacks, mock.supports_native_stacks(), "{}", forge.name());

    // nothing open yet: reads an empty snapshot
    let heads = vec!["cake/a".to_string(), "cake/b".to_string()];
    let (snap, _) = forge.read(repo, &heads).unwrap();
    assert!(snap.changes.is_empty() && snap.stacks.is_empty());

    // serve the plan: change requests created in order, numbers handed back by slice
    let ws = wants(&cut()).unwrap();
    let ops = plan_create(&ws, caps);
    assert_eq!(ops.iter().filter(|o| matches!(o, Op::Open(_))).count(), 2);
    assert_eq!(
        ops.iter().any(|o| matches!(o, Op::Stack(_))),
        mock.supports_native_stacks(),
        "stack ops only where the forge has native stacks"
    );
    let plan = forge.translate(repo, &ops).unwrap();
    assert!(!plan.is_empty());
    assert!(forge.show(&plan[0]).contains("cake/a"));
    let made = forge.apply(repo, &plan).unwrap();
    assert_eq!(made.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["a", "b"]);

    // what was made reads back as cake's own types
    let (snap, records) = forge.read(repo, &heads).unwrap();
    let a = snap.changes.iter().find(|c| c.head == "cake/a").expect("a is open");
    assert_eq!((a.number, a.base.as_str(), a.title.as_str()), (made[0].1, "main", "one"));
    assert!(a.draft, "draft state round-trips");
    assert_eq!(a.labels, ["x"]);
    assert_eq!(a.assignees, ["octo"]);
    assert_eq!(a.reviewers, ["rev"]);
    let b = snap.changes.iter().find(|c| c.head == "cake/b").unwrap();
    assert_eq!((b.base.as_str(), b.draft), ("cake/a", false), "b is based on a's branch");
    // parse reads the same records back
    assert_eq!(forge.parse(&records).unwrap().changes, snap.changes);

    // serving again changes nothing; a drifted title is one edit
    let (ops, diffs) = plan_update(&ws, &snap.changes, &snap.stacks, caps).unwrap();
    assert!(ops.is_empty() && diffs.is_empty(), "{ops:?} {diffs:?}");
    let mut drifted = cut();
    drifted.slices[0].title = "one, renamed".into();
    let ws2 = wants(&drifted).unwrap();
    let (ops, diffs) = plan_update(&ws2, &snap.changes, &snap.stacks, caps).unwrap();
    assert_eq!(diffs.iter().map(|d| d.field.as_str()).collect::<Vec<_>>(), ["title"]);
    assert!(matches!(&ops[0], Op::Edit { title: Some(t), .. } if t == "one, renamed"));
    let plan = forge.translate(repo, &ops).unwrap();
    assert_eq!(forge.apply(repo, &plan).unwrap().len(), 1);
    let (snap2, _) = forge.read(repo, &heads).unwrap();
    let a2 = snap2.changes.iter().find(|c| c.head == "cake/a").unwrap();
    assert_eq!(a2.title, "one, renamed");
    assert!(a2.draft, "an edit keeps the draft state");

    // making it ready, and labels, assignees and reviewers changing
    let mut ready = cut();
    ready.slices[0].title = "one, renamed".into();
    ready.slices[0].draft = Some(false);
    ready.slices[0].labels = Some(vec!["y".into()]);
    ready.slices[0].assignees = Some(vec!["octo2".into()]);
    ready.slices[0].reviewers = Some(vec![]);
    let (ops, diffs) = plan_update(&wants(&ready).unwrap(), &snap2.changes, &snap2.stacks, caps).unwrap();
    let fields: Vec<&str> = diffs.iter().map(|d| d.field.as_str()).collect();
    assert_eq!(fields, ["draft", "assignees", "reviewers", "labels"]);
    let plan = forge.translate(repo, &ops).unwrap();
    forge.apply(repo, &plan).unwrap();
    let (snap3, _) = forge.read(repo, &heads).unwrap();
    let a3 = snap3.changes.iter().find(|c| c.head == "cake/a").unwrap();
    assert!(!a3.draft);
    assert_eq!((a3.labels.as_slice(), a3.assignees.as_slice()), (&["y".to_string()][..], &["octo2".to_string()][..]));
    assert!(a3.reviewers.is_empty());

    // an op the forge cannot do is a typed error, never a silent no-op
    let stack = Op::Stack(vec![Ref::Number(1), Ref::Number(2)]);
    match forge.translate(repo, &[stack]) {
        Ok(p) => assert!(mock.supports_native_stacks() && !p.is_empty()),
        Err(e) => assert!(!mock.supports_native_stacks() && is_unsupported(&e), "{e:#}"),
    }

    // checks: the verdicts
    let (n, sha) = mock.seed("cake/c", "main", "three", "", false);
    assert_eq!(forge.checks(repo, &sha, None).unwrap().1, Checks::None);
    mock.set_checks(&sha, &[("build", "success"), ("test", "running")]);
    assert_eq!(forge.checks(repo, &sha, None).unwrap().1, Checks::Pending);
    let (_, sha_f) = mock.seed("cake/d", "main", "four", "", false);
    mock.set_checks(&sha_f, &[("build", "success"), ("ci-definition", "failure")]);
    let (runs, verdict) = forge.checks(repo, &sha_f, None).unwrap();
    assert_eq!(runs.len(), 2);
    assert!(matches!(verdict, Checks::Failed(f) if f.len() == 1 && f[0].starts_with("ci-definition")));
    assert_eq!(
        forge.checks(repo, &sha_f, Some("ci-definition")).unwrap().1,
        Checks::Accepted("ci-definition".into())
    );
    let (m, sha_g) = mock.seed("cake/e", "main", "five", "", false);
    mock.set_checks(&sha_g, &[("build", "success"), ("eval", "success")]);
    assert_eq!(forge.checks(repo, &sha_g, None).unwrap().1, Checks::Green);
    assert_eq!(forge.green_check_times(repo, &sha_g, "eval").unwrap().len(), 1);

    // status: state, checks and review
    mock.approve(m);
    let (snap4, _) = forge.read(repo, &["cake/e".to_string()]).unwrap();
    let rows = forge
        .status(repo, &[("e".to_string(), "cake/e".to_string())], &snap4.changes)
        .unwrap();
    assert_eq!((rows[0].pr, rows[0].state.as_str(), rows[0].review_decision.as_str()), (Some(m), "open", "APPROVED"));
    assert!(rows[0].checks.iter().any(|c| c.name == "eval"));
    let none = forge.status(repo, &[("z".to_string(), "cake/z".to_string())], &[]).unwrap();
    assert_eq!((none[0].pr, none[0].state.as_str()), (None, "none"));

    // branches
    mock.set_branch("cake/a", "tip-a");
    match forge.branch_tip(repo, "cake/a").unwrap() {
        BranchLookup::Found(t) => assert_eq!(t.commit, "tip-a"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(forge.branch_tip(repo, "nope").unwrap(), BranchLookup::Missing { why } if why == "404"));

    // what the forge says about unsigned commits is never guessed at
    match forge.unsigned_commit_blockers(repo, "cake/a") {
        Ok(v) => assert!(mock.can_rule_out_unsigned_rule() && v.is_empty()),
        Err(e) => assert!(!mock.can_rule_out_unsigned_rule() && is_unsupported(&e), "{e:#}"),
    }
    assert_eq!(forge.merge_base(repo, "main", "cake/a").unwrap(), "base0");

    // merging: a head that moved is refused, the right head merges, a bypass is only where it exists
    let moved = Merge { number: n, head_sha: "0".repeat(40), bypass_rules: false, commit_message: None };
    let out = forge.merge(repo, &moved).unwrap();
    assert_ne!(out.status, "merged");
    assert!(out.reason.is_some());
    let right = Merge { number: n, head_sha: sha.clone(), bypass_rules: false, commit_message: Some("msg".into()) };
    assert!(forge.describe_merge(repo, &right).headline.contains(&n.to_string()));
    let out = forge.merge(repo, &right).unwrap();
    assert_eq!(out.status, "merged", "{out:?}");
    let bypass = Merge { number: m, head_sha: sha_g.clone(), bypass_rules: true, commit_message: None };
    match forge.merge(repo, &bypass) {
        Ok(o) => assert!(mock.supports_bypass() && o.status == "merged", "{o:?}"),
        Err(e) => assert!(!mock.supports_bypass() && is_unsupported(&e), "{e:#}"),
    }
    forge.comment(repo, n, "audit").unwrap();
    assert!(forge.change_url(repo, n).contains(&n.to_string()));

    // cake holds no credential: nothing that left carried one
    let seen = mock.requests();
    assert!(seen.len() > 20, "the suite exercised the wire: {}", seen.len());
    for s in &seen {
        for (k, _) in &s.headers {
            let k = k.to_ascii_lowercase();
            assert!(
                !(k == "authorization" || k == "proxy-authorization" || k == "cookie" || k.contains("token") || k.contains("api-key") || k.contains("private")),
                "{} {}: a credential-like header left cake: {k}",
                s.method,
                s.path
            );
        }
    }
}

#[test]
fn github_behaves_as_a_forge() {
    suite(&github());
}

#[test]
fn gitlab_behaves_as_a_forge() {
    suite(&gitlab());
}

#[test]
fn a_forge_with_no_proxy_configured_fails_naming_the_variable_and_never_reaches_the_forge() {
    // no URL in the choice, and (in this test process) no CAKE_*_API: the call fails before any socket
    if std::env::var("CAKE_GITHUB_API").is_ok() || std::env::var("CAKE_GITLAB_API").is_ok() {
        return;
    }
    let gh = select(&Choice { forge: Some("github"), github: "api", ..Default::default() }).unwrap();
    let e = gh.read("o/r", &["x".into()]).unwrap_err().to_string();
    assert!(e.contains("CAKE_GITHUB_API"), "{e}");
    let gl = select(&Choice { forge: Some("gitlab"), ..Default::default() }).unwrap();
    let e = gl.read("o/r", &["x".into()]).unwrap_err().to_string();
    assert!(e.contains("CAKE_GITLAB_API"), "{e}");
}

#[test]
fn the_remote_url_names_the_forge_when_nothing_else_does() {
    use cake_forges::infer;
    assert_eq!(infer("git@gitlab.com:o/r.git"), Some("gitlab"));
    assert_eq!(infer("https://gitlab.example.com/o/r"), Some("gitlab"));
    assert_eq!(infer("ssh://git@github.com/o/r.git"), Some("github"));
    assert_eq!(infer("https://git.example.com/o/r"), None);
    let f = select(&Choice { remote_url: Some("git@gitlab.com:o/r.git"), ..Default::default() }).unwrap();
    if std::env::var("CAKE_FORGE").is_err() {
        assert_eq!(f.name(), "GitLab");
    }
    // an explicit forge beats the remote
    let f = select(&Choice { forge: Some("github"), remote_url: Some("git@gitlab.com:o/r.git"), ..Default::default() }).unwrap();
    assert_eq!(f.name(), "GitHub");
    assert!(select(&Choice { forge: Some("bitbucket"), ..Default::default() }).is_err());
}
