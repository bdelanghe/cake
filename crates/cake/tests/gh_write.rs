//! `cake gh write`: a comment, labels or a draft pull request, each written at most once, under
//! the write policy and `cake budget`'s rule. Offline: a stand-in gh (CAKE_GH) that records each
//! call and answers from files.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Seconds before the pools below reset.
const NOW: &str = "1797001911";
const COMMENTS: &str = "repos/bdelanghe/r/issues/7/comments";
const COMMENT_URL: &str = "https://github.com/bdelanghe/r/pull/7#issuecomment-11";

struct World {
    dir: tempfile::TempDir,
}

/// The name a call's files are kept under: `METHOD path` with every other character `_`, as the
/// stand-in gh makes it (`graphql` for the GraphQL query).
fn name(method: &str, path: &str) -> String {
    if method == "graphql" {
        return "graphql".into();
    }
    format!("{method} {path}").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

impl World {
    /// A stand-in gh: `gh api -X METHOD PATH ...` answers `r-<name>` (`api graphql`: `r-graphql`),
    /// or a 404 when there is none, and keeps what it was sent on stdin as `sent-<name>`. Every
    /// call is a line in `calls`. GitHub's rate limit has `rest` and `graphql` left.
    fn new(rest: u64, graphql: u64) -> World {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let gh = d.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nexport LC_ALL=C\nd='{d}'\necho \"$*\" >> \"$d/calls\"\n\
                 if [ \"$2\" = graphql ]; then k=graphql; else\n\
                 if [ \"$2\" = --hostname ]; then shift 2; fi\n\
                 k=$(printf '%s %s' \"$3\" \"$4\" | tr -c 'A-Za-z0-9' '_')\nfi\n\
                 cat > \"$d/sent-$k\"\n\
                 if [ -f \"$d/r-$k\" ]; then cat \"$d/r-$k\"; else printf 'HTTP/2.0 404 Not Found\\n\\n{{\"message\":\"Not Found\"}}'; fi\n",
                d = d.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let w = World { dir };
        w.route(
            "GET",
            "rate_limit",
            200,
            json!({"resources": {
                "core": {"limit": 5000, "remaining": rest, "reset": 1_797_002_411u64},
                "graphql": {"limit": 5000, "remaining": graphql, "reset": 1_797_002_448u64}}}),
        );
        w
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The stand-in answers `method path` (no leading `/`) with `status` and `body`.
    fn route(&self, method: &str, path: &str, status: u16, body: Value) {
        let file = format!("r-{}", name(method, path));
        std::fs::write(self.path().join(file), format!("HTTP/2.0 {status} X\n\n{body}")).unwrap();
    }

    /// What the stand-in was last sent for `method path`.
    fn sent(&self, method: &str, path: &str) -> Value {
        let text = std::fs::read_to_string(self.path().join(format!("sent-{}", name(method, path)))).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.path().join("calls")).unwrap_or_default().lines().map(String::from).collect()
    }

    /// The calls that change something on GitHub.
    fn writes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| ["-X POST", "-X PATCH", "-X PUT", "-X DELETE"].iter().any(|m| c.contains(m)))
            .collect()
    }

    fn ledger_path(&self) -> PathBuf {
        self.path().join("state/cake/gh-writes.jsonl")
    }

    fn ledger(&self) -> Vec<Value> {
        std::fs::read_to_string(self.ledger_path())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.path().join(name), text).unwrap();
    }

    /// `cake gh write <args[0]> --now NOW <rest>` with the stand-in gh and the ledger under
    /// `state/`; (status, stdout, stderr).
    fn cake(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_cake"))
            .current_dir(self.path())
            .env("CAKE_GH", self.path().join("gh"))
            .env("XDG_STATE_HOME", self.path().join("state"))
            .args(["gh", "write", args[0], "--now", NOW])
            .args(&args[1..])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
    }

    fn comment(&self, body_file: &str) -> (Option<i32>, String, String) {
        self.cake(&["comment", "--github-repo", "BDelanghe/r", "--pr", "7", "--body-file", body_file])
    }
}

fn posted(id: u64) -> Value {
    json!({"id": id, "html_url": format!("https://github.com/bdelanghe/r/pull/7#issuecomment-{id}")})
}

#[test]
fn a_comment_is_one_post_with_its_key_as_a_hidden_last_line() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello\r\nworld  \r\n\r\n");
    w.route("POST", COMMENTS, 201, posted(11));
    let (code, out, err) = w.comment("body.md");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, format!("{COMMENT_URL}\n"));
    assert!(w.calls()[0].contains("rate_limit"), "the budget is read before the write: {:?}", w.calls());
    assert_eq!(w.writes(), [format!("api -X POST {COMMENTS} -i --input -")]);
    let ledger = w.ledger();
    let states: Vec<&str> = ledger.iter().map(|l| l["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["sending", "done"]);
    let key = ledger[0]["key"].as_str().unwrap();
    assert_eq!(key.len(), 64);
    assert_eq!(ledger[1]["key"], key);
    assert_eq!((&ledger[1]["url"], &ledger[1]["repo"], &ledger[1]["number"]), (&json!(COMMENT_URL), &json!("bdelanghe/r"), &json!(7)));
    assert_eq!(w.sent("POST", COMMENTS), json!({"body": format!("Hello\nworld\n\n<!-- cake-write:{key} -->")}));
    assert!(!std::fs::read_to_string(w.ledger_path()).unwrap().contains("Hello"), "the ledger never holds the body");
}

#[test]
fn a_repeat_prints_the_first_result_and_sends_nothing() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello");
    w.route("POST", COMMENTS, 201, posted(11));
    let (code, first, err) = w.comment("body.md");
    assert_eq!(code, Some(0), "{err}");
    let calls = w.calls().len();
    // the same body with other line endings and trailing whitespace is the same write
    w.file("body.md", "Hello \r\n\r\n");
    w.route("POST", COMMENTS, 201, posted(12));
    let (code, again, err) = w.comment("body.md");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(again, first);
    assert!(err.contains("already written") && err.contains("nothing was sent"), "{err}");
    assert_eq!(w.calls().len(), calls, "not even the rate limit is read: {:?}", w.calls());
    assert_eq!(w.ledger().len(), 2);
}

#[test]
fn a_crash_between_the_write_and_its_record_finds_the_comment_and_writes_nothing() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello");
    w.route("POST", COMMENTS, 201, posted(11));
    assert_eq!(w.comment("body.md").0, Some(0));
    let sent = w.sent("POST", COMMENTS)["body"].as_str().unwrap().to_string();
    // the record of the result was lost: the ledger says only `sending`
    let sending = w.ledger()[0].clone();
    assert_eq!(sending["state"], "sending");
    std::fs::write(w.ledger_path(), format!("{sending}\n")).unwrap();
    // GitHub has the comment (as it gives bodies back, with \r\n), among another
    w.route(
        "GET",
        &format!("{COMMENTS}?per_page=100&page=1"),
        200,
        json!([{"id": 5, "body": "unrelated", "html_url": "https://github.com/bdelanghe/r/pull/7#issuecomment-5"},
               {"id": 11, "body": sent.replace('\n', "\r\n"), "html_url": COMMENT_URL}]),
    );
    w.route("POST", COMMENTS, 201, posted(12));
    let (code, out, err) = w.comment("body.md");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, format!("{COMMENT_URL}\n"));
    assert!(err.contains("found by its marker"), "{err}");
    assert_eq!(w.writes().len(), 1, "no second comment: {:?}", w.calls());
    let last = w.ledger().pop().unwrap();
    assert_eq!((&last["state"], &last["id"]), (&json!("done"), &json!(11)));
}

#[test]
fn a_sending_key_whose_comment_is_not_on_github_is_written() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello");
    w.route("POST", COMMENTS, 201, posted(11));
    assert_eq!(w.comment("body.md").0, Some(0));
    let sending = w.ledger()[0].clone();
    std::fs::write(w.ledger_path(), format!("{sending}\n")).unwrap();
    w.route("GET", &format!("{COMMENTS}?per_page=100&page=1"), 200, json!([{"id": 5, "body": "unrelated"}]));
    w.route("POST", COMMENTS, 201, posted(12));
    let (code, out, err) = w.comment("body.md");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.ends_with("issuecomment-12\n"), "{out}");
    assert_eq!(w.writes().len(), 2);
}

#[test]
fn an_edited_body_is_a_new_write() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello");
    w.route("POST", COMMENTS, 201, posted(11));
    assert_eq!(w.comment("body.md").0, Some(0));
    w.file("body.md", "Hello!");
    w.route("POST", COMMENTS, 201, posted(12));
    let (code, out, err) = w.comment("body.md");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.ends_with("issuecomment-12\n"), "{out}");
    assert_eq!(w.writes().len(), 2);
    let keys: std::collections::BTreeSet<String> =
        w.ledger().iter().map(|l| l["key"].as_str().unwrap().to_string()).collect();
    assert_eq!(keys.len(), 2);
}

#[test]
fn an_empathic_repository_is_refused_and_nothing_is_sent() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello");
    for repo in ["empathic/toolpath", "Empathic/Clax"] {
        let (code, out, err) =
            w.cake(&["comment", "--github-repo", repo, "--pr", "7", "--body-file", "body.md"]);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
        assert!(err.contains("Empathic repository") && err.contains("nothing was sent"), "{err}");
    }
    assert!(w.calls().is_empty(), "{:?}", w.calls());
    assert!(w.ledger().is_empty());
}

#[test]
fn an_owner_not_on_the_list_is_refused_and_nothing_is_sent() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Hello");
    let (code, _, err) = w.cake(&["comment", "--github-repo", "someone/r", "--pr", "7", "--body-file", "body.md"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("someone is not an owner cake gh write writes for"), "{err}");
    let (code, _, err) =
        w.cake(&["labels", "--github-repo", "someone/r", "--pr", "7", "--add", "a"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(w.calls().is_empty(), "{:?}", w.calls());
}

#[test]
fn a_body_over_the_cap_is_refused_and_nothing_is_sent() {
    let w = World::new(4000, 4000);
    w.file("body.md", &"a".repeat(65536));
    let (code, _, err) = w.comment("body.md");
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("at most 65536"), "{err}");
    assert!(w.calls().is_empty(), "{:?}", w.calls());
}

#[test]
fn a_write_at_the_reserve_is_refused_and_sends_nothing() {
    let w = World::new(1500, 4000);
    w.file("body.md", "Hello");
    w.route("POST", COMMENTS, 201, posted(11));
    let (code, out, err) = w.comment("body.md");
    assert_eq!((code, out.as_str()), (Some(75), ""), "{err}");
    assert!(
        err.contains("cake gh write: the shared GitHub budget is spent: wait: rest 1500 of 5000 left"),
        "{err}"
    );
    assert!(err.contains("resets") && err.contains("nothing was sent"), "{err}");
    assert!(w.writes().is_empty(), "{:?}", w.calls());
    assert!(w.ledger().is_empty(), "nothing is marked sending");
    // a key run may spend inside the reserve
    let (code, _, err) =
        w.cake(&["comment", "--github-repo", "bdelanghe/r", "--pr", "7", "--body-file", "body.md", "--for", "key-run"]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(w.writes().len(), 1);
}

#[test]
fn a_rate_limit_that_cannot_be_read_sends_nothing() {
    let w = World::new(4000, 4000);
    w.route("GET", "rate_limit", 500, json!({"message": "boom"}));
    w.file("body.md", "Hello");
    w.route("POST", COMMENTS, 201, posted(11));
    let (code, _, err) = w.comment("body.md");
    assert_ne!(code, Some(0), "{err}");
    assert!(err.contains("could not read GitHub's rate limit") && err.contains("nothing was sent"), "{err}");
    assert!(w.writes().is_empty(), "{:?}", w.calls());
}

fn labels(w: &World) -> (Option<i32>, String, String) {
    w.cake(&[
        "labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--add", "needs review", "--add", "a", "--add", "a",
        "--remove", "x/y",
    ])
}

fn label_routes(w: &World) {
    w.route("GET", "repos/bdelanghe/r/labels/needs%20review", 200, json!({"name": "needs review"}));
    w.route("GET", "repos/bdelanghe/r/labels/a", 200, json!({"name": "a"}));
    w.route("POST", "repos/bdelanghe/r/issues/7/labels", 200, json!([{"name": "a"}, {"name": "needs review"}, {"name": "x/y"}]));
    w.route("DELETE", "repos/bdelanghe/r/issues/7/labels/x%2Fy", 200, json!([{"name": "a"}, {"name": "needs review"}]));
}

#[test]
fn labels_are_added_and_removed_url_encoded_and_a_repeat_sends_nothing() {
    let w = World::new(4000, 4000);
    label_routes(&w);
    let (code, out, err) = labels(&w);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "bdelanghe/r#7 labels: +a +needs review -x/y\n");
    let calls = w.calls();
    assert!(calls.contains(&"api -X GET repos/bdelanghe/r/labels/needs%20review -i".to_string()), "{calls:?}");
    assert_eq!(
        w.writes(),
        [
            "api -X POST repos/bdelanghe/r/issues/7/labels -i --input -",
            "api -X DELETE repos/bdelanghe/r/issues/7/labels/x%2Fy -i",
        ]
    );
    assert_eq!(w.sent("POST", "repos/bdelanghe/r/issues/7/labels"), json!({"labels": ["a", "needs review"]}));
    let n = w.calls().len();
    let (code, again, err) = labels(&w);
    assert_eq!((code, again.as_str()), (Some(0), out.as_str()), "{err}");
    assert_eq!(w.calls().len(), n, "{:?}", w.calls());
}

#[test]
fn a_label_that_does_not_exist_is_refused_and_nothing_is_written() {
    let w = World::new(4000, 4000);
    w.route("POST", "repos/bdelanghe/r/issues/7/labels", 200, json!([]));
    let (code, _, err) = w.cake(&["labels", "--github-repo", "bdelanghe/r", "--pr", "7", "--add", "ghost"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("there is no label \"ghost\" in bdelanghe/r") && err.contains("creates none"), "{err}");
    assert!(w.writes().is_empty(), "{:?}", w.calls());
    assert!(w.ledger().is_empty(), "nothing is marked sending");
}

#[test]
fn a_crash_after_the_labels_were_written_writes_nothing_again() {
    let w = World::new(4000, 4000);
    label_routes(&w);
    assert_eq!(labels(&w).0, Some(0));
    let sending = w.ledger()[0].clone();
    std::fs::write(w.ledger_path(), format!("{sending}\n")).unwrap();
    // GitHub compares label names without case
    w.route("GET", "repos/bdelanghe/r/issues/7/labels?per_page=100&page=1", 200, json!([{"name": "A"}, {"name": "needs review"}]));
    let (code, out, err) = labels(&w);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "bdelanghe/r#7 labels: +a +needs review -x/y\n");
    assert_eq!(w.writes().len(), 2, "only the first run's two writes: {:?}", w.calls());
    assert_eq!(w.ledger().pop().unwrap()["state"], "done");
}

fn open_on_head(nodes: Value) -> Value {
    json!({"data": {"rateLimit": {"cost": 1}, "repository": {"h0": {"nodes": nodes}}}})
}

fn draft(w: &World) -> (Option<i32>, String, String) {
    w.cake(&[
        "draft-pr", "--github-repo", "bdelanghe/r", "--head", "wip/x", "--title", "Add x", "--body-file", "body.md",
    ])
}

#[test]
fn a_draft_pr_with_one_open_on_its_head_creates_nothing() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Why");
    w.route("graphql", "", 200, open_on_head(json!([{"number": 9, "url": "https://github.com/bdelanghe/r/pull/9"}])));
    w.route("POST", "repos/bdelanghe/r/pulls", 201, json!({"number": 10, "html_url": "https://github.com/bdelanghe/r/pull/10"}));
    let (code, out, err) = draft(&w);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "https://github.com/bdelanghe/r/pull/9\n");
    assert!(err.contains("already has an open pull request from wip/x"), "{err}");
    assert!(w.writes().is_empty(), "{:?}", w.calls());
    let q = w.sent("graphql", "");
    assert_eq!(q["variables"]["h0"], "wip/x");
}

#[test]
fn a_draft_pr_is_always_a_draft_and_a_repeat_sends_nothing() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Why\r\n");
    w.route("graphql", "", 200, open_on_head(json!([])));
    w.route("GET", "repos/bdelanghe/r", 200, json!({"default_branch": "trunk", "full_name": "bdelanghe/r"}));
    w.route("POST", "repos/bdelanghe/r/pulls", 201, json!({"number": 10, "html_url": "https://github.com/bdelanghe/r/pull/10"}));
    let (code, out, err) = draft(&w);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "https://github.com/bdelanghe/r/pull/10\n");
    assert_eq!(w.writes(), ["api -X POST repos/bdelanghe/r/pulls -i --input -"]);
    assert_eq!(
        w.sent("POST", "repos/bdelanghe/r/pulls"),
        json!({"title": "Add x", "head": "wip/x", "base": "trunk", "body": "Why", "draft": true})
    );
    let n = w.calls().len();
    let (code, again, err) = draft(&w);
    assert_eq!((code, again.as_str()), (Some(0), out.as_str()), "{err}");
    assert_eq!(w.calls().len(), n, "{:?}", w.calls());
}

#[test]
fn a_crash_after_the_draft_pr_was_opened_finds_it_and_opens_nothing() {
    let w = World::new(4000, 4000);
    w.file("body.md", "Why");
    w.route("graphql", "", 200, open_on_head(json!([])));
    w.route("GET", "repos/bdelanghe/r", 200, json!({"default_branch": "main"}));
    w.route("POST", "repos/bdelanghe/r/pulls", 201, json!({"number": 10, "html_url": "https://github.com/bdelanghe/r/pull/10"}));
    assert_eq!(draft(&w).0, Some(0));
    let sending = w.ledger()[0].clone();
    std::fs::write(w.ledger_path(), format!("{sending}\n")).unwrap();
    w.route("graphql", "", 200, open_on_head(json!([{"number": 10, "url": "https://github.com/bdelanghe/r/pull/10"}])));
    let (code, out, err) = draft(&w);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "https://github.com/bdelanghe/r/pull/10\n");
    assert_eq!(w.writes().len(), 1, "{:?}", w.calls());
    let last = w.ledger().pop().unwrap();
    assert_eq!((&last["state"], &last["number"]), (&json!("done"), &json!(10)));
}

#[test]
fn there_is_no_merge_and_no_passthrough() {
    let w = World::new(4000, 4000);
    for verb in ["merge", "ready", "close", "call"] {
        let (code, _, err) = w.cake(&[verb, "--github-repo", "bdelanghe/r", "--pr", "7"]);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.starts_with("usage: cake gh write comment"), "{err}");
    }
    assert!(w.calls().is_empty(), "{:?}", w.calls());
}
