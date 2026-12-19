//! `cake gh checks`: why a commit's checks failed, or why they wait, read in one pass instead of
//! `gh run view --log-failed`, `gh run list --commit` and `gh api .../actions/runners` by hand.
//!
//! `cake gh checks --github-repo o/r --head <40-hex sha> [--for background|key-run] [--github gh]
//! [--json]`: each check run on the commit (name, status, conclusion, job URL). For a failed
//! Actions job: the failing tests (nextest's `FAIL [` lines) and at most [`MAX_LOG_LINES`] lines
//! of its log, from around the lines that say `panicked`, `FAILED`, `error`, `left:` or `right:`.
//! For a queued Actions job: the runner labels it asks for, and which of the repository's
//! registered runners carry them, are online and are idle.
//!
//! It reads only, through REST, and spends only under `cake budget`'s rule, as `cake gh read`
//! does (gh_read.rs): `GET /rate_limit` first, and a background read that would cut into the REST
//! pool's reserve is refused before anything is sent, exit 75.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;
use crate::gh_read::{REFUSED, may_spend, owner_name};

/// At most this many lines of one failed job's log.
pub const MAX_LOG_LINES: usize = 60;
/// At most this many job reads (a failed job's log, a queued job's labels) in one pass.
pub const MAX_JOB_READS: usize = 10;
/// A log line with one of these is kept, with a few lines around it.
const MARKS: [&str; 5] = ["panicked", "FAILED", "error", "left:", "right:"];
/// Lines kept before and after a marked line.
const BEFORE: usize = 2;
const AFTER: usize = 3;

/// `--head`: a full commit SHA, 40 hex digits, lowercased. A branch name or a short SHA is refused.
pub fn head_sha(sha: &str) -> Result<String> {
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--head takes a commit's full 40-hex SHA, got {sha:?}");
    }
    Ok(sha.to_ascii_lowercase())
}

/// The check runs of a `GET .../commits/{sha}/check-runs` answer: name, status, conclusion, the
/// job URL, its id, and whether GitHub Actions ran it (only then is the id a job's id).
pub fn checks(v: &Value) -> Vec<Value> {
    v["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let url = if c["html_url"].is_string() { &c["html_url"] } else { &c["details_url"] };
            let actions = c["app"]["slug"] == "github-actions";
            json!({
                "id": c["id"],
                "name": c["name"],
                "status": c["status"],
                "conclusion": c["conclusion"],
                "url": url,
                "actions": actions,
            })
        })
        .collect()
}

/// A check that failed: its log is worth reading.
fn failed(c: &Value) -> bool {
    matches!(c["conclusion"].as_str(), Some("failure" | "timed_out"))
}

/// A check that waits for a runner.
fn queued(c: &Value) -> bool {
    c["status"] == "queued"
}

/// One log line without GitHub's timestamp prefix (`2026-12-19T04:25:00.1234567Z `), a byte order
/// mark, or terminal colour codes.
fn plain(line: &str) -> String {
    let line = line.trim_start_matches('\u{feff}');
    let line = match line.split_once(' ') {
        Some((t, rest))
            if t.len() >= 20 && t.ends_with('Z') && t.as_bytes()[4] == b'-' && t.contains('T') =>
        {
            rest
        }
        _ => line,
    };
    let mut out = String::with_capacity(line.len());
    let mut escape = false;
    for c in line.chars() {
        if escape {
            escape = !c.is_ascii_alphabetic();
        } else if c == '\u{1b}' {
            escape = true;
        } else {
            out.push(c);
        }
    }
    out
}

/// The test a nextest `FAIL [   0.004s] crate::bin test_name` line names (a `(3/40)` counter
/// before the name is dropped).
fn failing_test(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix("FAIL [")?;
    let (_, name) = rest.split_once(']')?;
    let name = name.trim();
    let name = match name.split_once(' ') {
        Some((n, r)) if n.starts_with('(') && n.ends_with(')') => r.trim(),
        _ => name,
    };
    (!name.is_empty()).then(|| name.to_string())
}

/// What to show of a failed job's log: its failing tests, each named once, and at most
/// [`MAX_LOG_LINES`] lines (1-based number, text) from around the marked lines, the last ones
/// when there are more. A log with no marked line gives its last lines.
pub fn excerpt(log: &str) -> (Vec<String>, Vec<(usize, String)>) {
    let lines: Vec<String> = log.lines().map(plain).collect();
    let mut keep = vec![false; lines.len()];
    let mut tests: Vec<String> = vec![];
    for (i, l) in lines.iter().enumerate() {
        if let Some(t) = failing_test(l)
            && !tests.contains(&t)
        {
            tests.push(t);
        }
        if MARKS.iter().any(|m| l.contains(m)) {
            let to = (i + AFTER).min(lines.len() - 1);
            keep[i.saturating_sub(BEFORE)..=to].fill(true);
        }
    }
    if !keep.contains(&true) {
        let from = lines.len().saturating_sub(MAX_LOG_LINES);
        keep[from..].fill(true);
    }
    let mut kept: Vec<(usize, String)> = lines
        .into_iter()
        .enumerate()
        .filter(|(i, _)| keep[*i])
        .map(|(i, l)| (i + 1, l))
        .collect();
    if kept.len() > MAX_LOG_LINES {
        kept.drain(..kept.len() - MAX_LOG_LINES);
    }
    (tests, kept)
}

/// The repository's runners (a `GET .../actions/runners` answer) that carry every label in
/// `asks` (case aside): how many are registered, how many online, and the names of the online
/// ones that are idle.
pub fn runners_for(asks: &[String], runners: &Value) -> Value {
    let matching: Vec<&Value> = runners["runners"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            let has: Vec<String> = r["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l["name"].as_str())
                .map(str::to_lowercase)
                .collect();
            asks.iter().all(|a| has.contains(&a.to_lowercase()))
        })
        .collect();
    let online: Vec<&Value> = matching.iter().copied().filter(|r| r["status"] == "online").collect();
    let idle: Vec<&str> =
        online.iter().filter(|r| r["busy"] == false).filter_map(|r| r["name"].as_str()).collect();
    json!({"registered": matching.len(), "online": online.len(), "idle": idle})
}

/// `cake gh checks ...`: the status to exit with.
pub fn main(args: &[String], now: u64, as_json: bool) -> Result<i32> {
    let flag = |name: &str| -> Option<String> {
        args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).last()
    };
    let repo = flag("--github-repo").unwrap_or_default();
    owner_name(&repo)?;
    let head = head_sha(&flag("--head").unwrap_or_default())?;
    let who = match flag("--for").as_deref() {
        None | Some("background") => budget::Caller::Background,
        Some("key-run") => budget::Caller::KeyRun,
        Some(other) => bail!("--for takes `background` or `key-run`, not {other:?}"),
    };
    let url = cake_gh::client::base(flag("--github").as_deref());
    // a rate limit that cannot be read is not taken as room left
    let pools = budget::read(&url).map_err(|e| {
        anyhow!("cake gh checks: could not read GitHub's rate limit ({e}); nothing was sent")
    })?;
    if let Err(why) = may_spend(&pools, "rest", who, now) {
        eprintln!("cake gh checks: {why}");
        return Ok(REFUSED);
    }
    let client = cake_gh::client::Client::ambient(&url);
    let runs = crate::gh_get(
        &client,
        &format!("/repos/{repo}/commits/{head}/check-runs?per_page=100"),
    )?;
    let mut out = checks(&runs);
    let mut reads = 0;
    let mut waiting = false;
    for c in out.iter_mut().filter(|c| c["actions"] == true) {
        let Some(id) = c["id"].as_u64() else { continue };
        if (!failed(c) && !queued(c)) || reads == MAX_JOB_READS {
            continue;
        }
        reads += 1;
        if failed(c) {
            let path = format!("/repos/{repo}/actions/jobs/{id}/logs");
            let (status, log) = client.send_text(&cake_gh::Request {
                method: "GET".into(),
                path: path.clone(),
                body: Value::Null,
                slice: None,
            })?;
            if status >= 300 {
                c["log_error"] = json!(format!("GET {path} -> {status}"));
                continue;
            }
            let (tests, lines) = excerpt(&log);
            c["failed_tests"] = json!(tests);
            c["log"] = lines.into_iter().map(|(n, t)| json!({"line": n, "text": t})).collect();
        } else {
            let job = crate::gh_get(&client, &format!("/repos/{repo}/actions/jobs/{id}"))?;
            c["labels"] = job["labels"].clone();
            waiting = true;
        }
    }
    if waiting {
        let path = format!("/repos/{repo}/actions/runners?per_page=100");
        let runners = crate::gh_get(&client, &path);
        for c in out.iter_mut().filter(|c| c["labels"].is_array()) {
            c["runners"] = match &runners {
                Ok(r) => {
                    let asks: Vec<String> = c["labels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|l| l.as_str().map(String::from))
                        .collect();
                    runners_for(&asks, r)
                }
                Err(e) => json!({"error": e.to_string()}),
            };
        }
    }
    let a = json!({
        "repo": repo,
        "head": head,
        "total_count": runs["total_count"],
        "checks": out,
    });
    if as_json {
        println!("{a}");
        return Ok(0);
    }
    for c in a["checks"].as_array().into_iter().flatten() {
        println!(
            "{}: {} {} {}",
            c["name"].as_str().unwrap_or("?"),
            c["status"].as_str().unwrap_or("?"),
            c["conclusion"].as_str().unwrap_or("-"),
            c["url"].as_str().unwrap_or("")
        );
        if let Some(e) = c["log_error"].as_str() {
            println!("  log not read: {e}");
        }
        let tests: Vec<&str> =
            c["failed_tests"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !tests.is_empty() {
            println!("  failed tests: {}", tests.join(", "));
        }
        for l in c["log"].as_array().into_iter().flatten() {
            println!("  {:>6}| {}", l["line"].as_u64().unwrap_or(0), l["text"].as_str().unwrap_or(""));
        }
        if let Some(labels) = c["labels"].as_array() {
            let asks: Vec<&str> = labels.iter().filter_map(Value::as_str).collect();
            let r = &c["runners"];
            let runners = match r["error"].as_str() {
                Some(e) => format!("runners not read: {e}"),
                None => {
                    let idle: Vec<&str> =
                        r["idle"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    format!(
                        "{} registered runner(s) carry them, {} online, idle: {}",
                        r["registered"],
                        r["online"],
                        if idle.is_empty() { "none".to_string() } else { idle.join(", ") }
                    )
                }
            };
            println!("  asks for: {}; {runners}", asks.join(", "));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::{Caller, Pool};

    const NOW: u64 = 1_797_001_911;

    #[test]
    fn only_a_full_sha_is_a_head() {
        let sha = "AB".repeat(20);
        assert_eq!(head_sha(&sha).unwrap(), "ab".repeat(20));
        assert!(head_sha("abc1234").is_err());
        assert!(head_sha("main").is_err());
        assert!(head_sha(&"g".repeat(40)).is_err());
    }

    #[test]
    fn only_the_rest_pool_decides_a_checks_read() {
        let pools = |rest: u64| {
            vec![
                Pool { name: "rest".into(), limit: 5000, remaining: rest, reset: 1_797_002_411 },
                Pool { name: "graphql".into(), limit: 5000, remaining: 0, reset: 1_797_002_448 },
            ]
        };
        assert!(may_spend(&pools(1501), "rest", Caller::Background, NOW).is_ok());
        let why = may_spend(&pools(1500), "rest", Caller::Background, NOW).unwrap_err();
        assert!(why.contains("wait: rest 1500 of 5000 left") && why.ends_with("nothing was sent"), "{why}");
        assert!(may_spend(&pools(1500), "rest", Caller::KeyRun, NOW).is_ok());
        let graphql_only = vec![pools(5000).remove(1)];
        assert!(may_spend(&graphql_only, "rest", Caller::KeyRun, NOW).unwrap_err().contains("no REST pool"));
    }

    #[test]
    fn each_check_run_gives_its_name_state_and_job_url() {
        let v = json!({"total_count": 2, "check_runs": [
            {"id": 11, "name": "test", "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"},
             "html_url": "https://github.com/o/r/actions/runs/5/job/11", "details_url": "https://example.invalid/d"},
            {"id": 12, "name": "codex", "status": "queued", "conclusion": null, "app": {"slug": "other"},
             "html_url": null, "details_url": "https://example.invalid/12"}]});
        let c = checks(&v);
        assert_eq!(c[0]["url"], "https://github.com/o/r/actions/runs/5/job/11");
        assert_eq!((c[0]["actions"].clone(), c[1]["actions"].clone()), (json!(true), json!(false)));
        assert_eq!(c[1]["url"], "https://example.invalid/12");
        assert!(failed(&c[0]) && !queued(&c[0]) && queued(&c[1]));
    }

    #[test]
    fn the_excerpt_keeps_the_lines_around_a_panic_and_names_the_failing_tests() {
        let mut log = String::from("\u{feff}2026-12-19T04:25:00.1000000Z Run cargo nextest run\n");
        for i in 0..100 {
            log.push_str(&format!("2026-12-19T04:25:01.0000000Z    Compiling crate{i}\n"));
        }
        log.push_str("2026-12-19T04:25:02.0000000Z         \u{1b}[31mFAIL\u{1b}[0m [   0.004s] (3/40) cake::gh_checks a_test\n");
        log.push_str("thread 'a_test' panicked at src/x.rs:1:1:\n");
        log.push_str("assertion `left == right` failed\n  left: 1\n right: 2\n");
        log.push_str("        FAIL [   0.004s] cake::gh_checks a_test\n");
        log.push_str("after 1\nafter 2\nafter 3\nafter 4\n");
        let (tests, lines) = excerpt(&log);
        assert_eq!(tests, ["cake::gh_checks a_test"]);
        let texts: Vec<&str> = lines.iter().map(|(_, t)| t.as_str()).collect();
        assert!(texts.contains(&"thread 'a_test' panicked at src/x.rs:1:1:"), "{texts:?}");
        assert!(texts.contains(&"  left: 1") && texts.contains(&" right: 2"), "{texts:?}");
        assert!(texts.contains(&"   Compiling crate99") && !texts.contains(&"   Compiling crate98"), "{texts:?}");
        assert!(texts.contains(&"after 2") && !texts.contains(&"after 3"), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("2026-12-19T") || t.contains('\u{1b}')), "{texts:?}");
        assert_eq!(lines[0].0, 101, "line numbers count from 1: {lines:?}");
    }

    #[test]
    fn the_excerpt_is_at_most_sixty_lines_and_keeps_the_last() {
        let log: String = (1..=500).map(|i| format!("error {i}\n")).collect();
        let (_, lines) = excerpt(&log);
        assert_eq!(lines.len(), MAX_LOG_LINES);
        assert_eq!((lines[0].0, lines[59].1.as_str()), (441, "error 500"));
        let quiet: String = (1..=100).map(|i| format!("ok {i}\n")).collect();
        let (tests, lines) = excerpt(&quiet);
        assert!(tests.is_empty());
        assert_eq!((lines.len(), lines[0].0), (MAX_LOG_LINES, 41), "no marked line: the last lines");
        assert!(excerpt("").1.is_empty());
    }

    #[test]
    fn a_runner_matches_only_when_it_has_every_label_asked() {
        let runners = json!({"total_count": 3, "runners": [
            {"name": "a", "status": "online", "busy": true, "labels": [{"name": "self-hosted"}, {"name": "Linux"}, {"name": "nix"}]},
            {"name": "b", "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}, {"name": "nix"}]},
            {"name": "c", "status": "offline", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}, {"name": "nix"}]},
            {"name": "d", "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}]}]});
        let asks = vec!["self-hosted".to_string(), "linux".to_string(), "nix".to_string()];
        assert_eq!(runners_for(&asks, &runners), json!({"registered": 3, "online": 2, "idle": ["b"]}));
        let hosted = vec!["ubuntu-latest".to_string()];
        assert_eq!(runners_for(&hosted, &runners), json!({"registered": 0, "online": 0, "idle": []}));
    }
}
