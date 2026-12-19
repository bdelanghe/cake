//! `cake gh checks`: why a commit's checks failed, or why they wait, read in one pass instead of
//! `gh run view --log-failed`, `gh run list --commit` and `gh api .../actions/runners` by hand.
//!
//! `cake gh checks --github-repo o/r --head <40-hex sha> [--for background|key-run] [--github gh]
//! [--json]`: each check run on the commit (name, status, conclusion, job URL). For a failed
//! Actions job: its failing tests (nextest's `FAIL [` lines, libtest's `... FAILED` lines), the
//! locations it panicked at, the names of its failed steps, and the job's URL, where a person
//! reads the full log on GitHub under their own access. For a queued Actions job: the runner
//! labels it asks for, and which of the repository's registered runners carry them, are online
//! and are idle.
//!
//! It reads only, through REST, and spends only under `cake budget`'s rule, as `cake gh read`
//! does (gh_read.rs): `GET /rate_limit` first, and a read is cleared only when the REST pool
//! covers its worst case, [`WORST_CASE`] requests, with every one of them passing that rule; a
//! background read that would cut into the reserve is refused before anything is sent, exit 75.
//! The pass never sends more than it was cleared for: past that it stops and says what it read.
//!
//! It prints no log text. Each field it takes from a job's log or steps is built from a strict
//! allow-list of characters, and a value with any other character in it, or a token-shaped run,
//! is dropped whole, never masked: test names (`[A-Za-z0-9_:./-]`), panic locations (a path of
//! `[A-Za-z0-9_./-]` and two numbers; the panic message is never read) and failed step names (a
//! test name's characters and spaces). The log's free text, and any secret in it, never reaches
//! the output.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;
use crate::gh_read::{REFUSED, may_spend, owner_name};

/// At most this many jobs read in one pass: a failed job's steps and log, a queued job's labels.
pub const MAX_JOB_READS: usize = 10;
/// The most REST requests one pass may send, cleared before the first: the check runs, a job
/// read and a log read for each of at most [`MAX_JOB_READS`] jobs, and the runners.
pub const WORST_CASE: u64 = 1 + 2 * MAX_JOB_READS as u64 + 1;
/// The longest test name, or part of one, that is kept.
const MAX_NAME: usize = 200;
/// The longest panic path, or job URL, that is kept.
const MAX_PATH: usize = 300;
/// The longest failed step name that is kept.
const MAX_STEP: usize = 120;
/// Said with what a failed job gives, in the text and the JSON.
const NO_LOG_TEXT: &str = "cake prints no log text, only test names, panic locations, step \
                           names and the job URL; the full log is at the job URL";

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

/// Whether `s` has at most `max` bytes, each one `ok` allows, and no token-shaped run: a run of
/// 16 or more letters and digits with a digit or a capital letter in it, or of 32 or more of any.
/// A value that fails is dropped whole, never masked.
fn allowed(s: &str, max: usize, ok: fn(u8) -> bool) -> bool {
    if s.is_empty() || s.len() > max || !s.bytes().all(ok) {
        return false;
    }
    let mixed = |run: &str| run.bytes().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    !s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|run| run.len() >= 32 || (run.len() >= 16 && mixed(run)))
}

/// A test name's characters: `[A-Za-z0-9_:./-]`.
fn name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"_:./-".contains(&c)
}

/// A panic location's path characters: `[A-Za-z0-9_./-]`.
fn path_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"_./-".contains(&c)
}

/// A step name's characters: a test name's, and a space.
fn step_char(c: u8) -> bool {
    name_char(c) || c == b' '
}

/// Whether `s` may be printed as a test name, or one part of one: `^[A-Za-z0-9_:./-]{1,200}$`
/// with no token-shaped run (see [`allowed`]).
pub fn test_name(s: &str) -> bool {
    allowed(s, MAX_NAME, name_char)
}

/// The test a nextest `FAIL [   0.004s] crate::bin test::path` line (a `(3/40)` counter before
/// the name is dropped) or a libtest `test test::path ... FAILED` line names, when each part of
/// it passes [`test_name`]. Anything else in the name, a tab or a third part, drops it.
fn failing_test(line: &str) -> Option<String> {
    let line = line.trim_matches(' ');
    if let Some(name) = line.strip_prefix("test ").and_then(|r| r.strip_suffix(" ... FAILED")) {
        return test_name(name).then(|| name.to_string());
    }
    let (_, rest) = line.strip_prefix("FAIL [")?.split_once(']')?;
    let mut parts: Vec<&str> = rest.split(' ').filter(|p| !p.is_empty()).collect();
    if parts.first().is_some_and(|p| p.starts_with('(') && p.ends_with(')')) {
        parts.remove(0);
    }
    match parts[..] {
        [krate, path] if test_name(krate) && test_name(path) => Some(format!("{krate} {path}")),
        _ => None,
    }
}

/// A run of ASCII digits as a number.
fn number(s: &str) -> Option<u32> {
    if s.bytes().all(|c| c.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// The location a `panicked at <path>:<line>:<col>` line names: the path, when it is
/// `^[A-Za-z0-9_./-]{1,300}$` with no token-shaped run, and the two numbers. The panic message
/// is never read.
pub fn panic_at(line: &str) -> Option<(String, u32, u32)> {
    let (_, rest) = line.split_once("panicked at ")?;
    let loc = rest.split(' ').next()?;
    let loc = loc.strip_suffix(':').or_else(|| loc.strip_suffix(',')).unwrap_or(loc);
    let mut parts = loc.rsplitn(3, ':');
    let (col, row, path) = (parts.next()?, parts.next()?, parts.next()?);
    let (row, col) = (number(row)?, number(col)?);
    allowed(path, MAX_PATH, path_char).then(|| (path.to_string(), row, col))
}

/// What a failed job's log gives: its failing tests and its panic locations, each once, in the
/// order the log has them. No other log text is kept.
pub fn log_facts(log: &str) -> (Vec<String>, Vec<(String, u32, u32)>) {
    let mut tests: Vec<String> = vec![];
    let mut panics: Vec<(String, u32, u32)> = vec![];
    for line in log.lines().map(plain) {
        if let Some(t) = failing_test(&line)
            && !tests.contains(&t)
        {
            tests.push(t);
        }
        if let Some(p) = panic_at(&line)
            && !panics.contains(&p)
        {
            panics.push(p);
        }
    }
    (tests, panics)
}

/// The names of a job's failed steps (`steps[].name` where the conclusion is `failure`, from a
/// `GET .../actions/jobs/{id}` answer), each kept only when it is at most 120 of
/// `[A-Za-z0-9_:./ -]` with no token-shaped run.
pub fn failed_steps(job: &Value) -> Vec<String> {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["conclusion"] == "failure")
        .filter_map(|s| s["name"].as_str())
        .filter(|n| allowed(n, MAX_STEP, step_char))
        .map(String::from)
        .collect()
}

/// The job's `html_url`, where a person reads its full log on GitHub under their own access:
/// an `https://` URL of [`name_char`]s only, else none.
pub fn log_url(job: &Value) -> Option<String> {
    let url = job["html_url"].as_str()?;
    let ok = url.starts_with("https://") && url.len() <= MAX_PATH && url.bytes().all(name_char);
    ok.then(|| url.to_string())
}

/// Whether `who` may send up to `n` REST requests now: each of them must pass [`may_spend`]'s
/// rule, so the REST pool, less the first `n - 1`, must still allow one more.
pub fn may_spend_up_to(
    pools: &[budget::Pool],
    n: u64,
    who: budget::Caller,
    now: u64,
) -> Result<(), String> {
    may_spend(pools, "rest", who, now)?;
    let Some(pool) = pools.iter().find(|p| p.name == "rest") else {
        return Err("GitHub's rate limit names no REST pool; nothing was sent".into());
    };
    let before_last = n.saturating_sub(1);
    let last = budget::Pool { remaining: pool.remaining.saturating_sub(before_last), ..pool.clone() };
    match budget::verdict(&last, who) {
        budget::Verdict::Go => Ok(()),
        budget::Verdict::Wait { .. } => {
            let floor = match who {
                budget::Caller::KeyRun => 0,
                budget::Caller::Background => budget::reserve_of(pool),
            };
            Err(format!(
                "the shared GitHub budget cannot cover this read: it may send up to {n} REST \
                 requests, and rest has {} of {} left, the last {floor} kept for runs under the \
                 owner's key; nothing was sent",
                pool.remaining, pool.limit
            ))
        }
    }
}

/// The REST requests a pass was cleared to send, and how many it has sent.
struct Spend {
    cleared: u64,
    sent: u64,
}

impl Spend {
    /// Count one more request, or `false` when it would go beyond what was cleared.
    fn take(&mut self) -> bool {
        if self.sent >= self.cleared {
            return false;
        }
        self.sent += 1;
        true
    }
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

/// The strings of a JSON array, or none.
fn strs(v: &Value) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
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
    // cleared once, for the worst case, before the first request; never more is sent
    if let Err(why) = may_spend_up_to(&pools, WORST_CASE, who, now) {
        eprintln!("cake gh checks: {why}");
        return Ok(REFUSED);
    }
    let mut spend = Spend { cleared: WORST_CASE, sent: 0 };
    let mut stopped = None;
    let stop = |left: &str| {
        format!(
            "stopped before {left}: it would send more than the {WORST_CASE} REST requests the \
             budget was cleared for; what was read is above"
        )
    };
    let client = cake_gh::client::Client::ambient(&url);
    spend.take();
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
        if !spend.take() {
            stopped = Some(stop("the rest of the jobs"));
            break;
        }
        reads += 1;
        let job = crate::gh_get(&client, &format!("/repos/{repo}/actions/jobs/{id}"))?;
        if !failed(c) {
            c["labels"] = job["labels"].clone();
            waiting = true;
            continue;
        }
        c["failed_steps"] = json!(failed_steps(&job));
        c["log_url"] = json!(log_url(&job));
        if !spend.take() {
            stopped = Some(stop("the rest of the logs"));
            break;
        }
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
        let (tests, panics) = log_facts(&log);
        c["failing_tests"] = json!(tests);
        c["panics"] = panics
            .into_iter()
            .map(|(path, line, column)| json!({"path": path, "line": line, "column": column}))
            .collect();
    }
    if waiting && !spend.take() {
        stopped.get_or_insert_with(|| stop("the runners"));
    } else if waiting {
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
    let read_failed = out.iter().any(|c| c["failed_steps"].is_array());
    let mut a = json!({
        "repo": repo,
        "head": head,
        "total_count": runs["total_count"],
        "checks": out,
    });
    if read_failed {
        a["log_text"] = json!(NO_LOG_TEXT);
    }
    if let Some(s) = &stopped {
        a["stopped"] = json!(s);
    }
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
        let steps = strs(&c["failed_steps"]);
        if !steps.is_empty() {
            println!("  failed steps: {}", steps.join(", "));
        }
        let tests = strs(&c["failing_tests"]);
        if !tests.is_empty() {
            println!("  failing tests: {}", tests.join(", "));
        }
        let panics: Vec<String> = c["panics"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                format!("{}:{}:{}", p["path"].as_str().unwrap_or("?"), p["line"], p["column"])
            })
            .collect();
        if !panics.is_empty() {
            println!("  panicked at: {}", panics.join(", "));
        }
        if let Some(u) = c["log_url"].as_str() {
            println!("  full log: {u}");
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
    if read_failed {
        println!("({NO_LOG_TEXT})");
    }
    if let Some(s) = &stopped {
        println!("{s}");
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
    fn the_log_gives_its_failing_tests_and_panic_locations_once_and_no_other_text() {
        let mut log = String::from("\u{feff}2026-12-19T04:25:00.1000000Z Run cargo nextest run\n");
        log.push_str("2026-12-19T04:25:02.0000000Z         \u{1b}[31mFAIL\u{1b}[0m [   0.004s] (3/40) cake::gh_checks a_test\n");
        log.push_str("thread 'a_test' panicked at src/x.rs:12:5:\n");
        log.push_str("assertion `left == right` failed\n  left: 1\n right: 2\n");
        log.push_str("        FAIL [   0.004s] cake::gh_checks a_test\n");
        log.push_str("test tests::b_test ... FAILED\n");
        log.push_str("thread 'b_test' panicked at crates/cake/src/y.rs:3:9: left was 1\n");
        let (tests, panics) = log_facts(&log);
        assert_eq!(tests, ["cake::gh_checks a_test", "tests::b_test"]);
        assert_eq!(
            panics,
            [("src/x.rs".to_string(), 12, 5), ("crates/cake/src/y.rs".to_string(), 3, 9)]
        );
        assert_eq!(log_facts(""), (vec![], vec![]));
    }

    #[test]
    fn the_allow_list_keeps_a_test_path_and_drops_anything_else() {
        for kept in ["cake::gh_checks::a_test", "tests/gh_checks.rs", "a-b.c_d", "x"] {
            assert!(test_name(kept), "{kept}");
        }
        // built at run time, so no whole token sits in the source
        let token = format!("gh{}_{}", "s", "Zx9".repeat(12));
        let asia = format!("AS{}{}", "IA", "QWERTY2345678901");
        let hex = "0123456789abcdef".repeat(2);
        for dropped in [
            "a=b".to_string(),
            "a\"b".to_string(),
            "a'b".to_string(),
            "a b".to_string(),
            "a\tb".to_string(),
            format!("uses_{token}"),
            format!("cake::{asia}"),
            format!("sha_{hex}"),
            String::new(),
            "a".repeat(MAX_NAME + 1),
        ] {
            assert!(!test_name(&dropped), "{dropped:?}");
        }
        let line = |name: &str| format!("        FAIL [   0.004s] cake::deploy {name}");
        assert_eq!(failing_test(&line("a_test")).as_deref(), Some("cake::deploy a_test"));
        for dropped in ["a_test\tsecret99", "a_test extra", "pw=hunter2", "\"quoted\""] {
            assert_eq!(failing_test(&line(dropped)), None, "{dropped:?}");
        }
        assert_eq!(failing_test(&line(&format!("uses_{token}"))), None);
        assert_eq!(failing_test("test a=b ... FAILED"), None);
        assert_eq!(failing_test("test a\tb ... FAILED"), None);
    }

    #[test]
    fn a_panic_line_keeps_only_its_path_line_and_column() {
        let at = panic_at;
        assert_eq!(
            at("thread 'a' panicked at src/x.rs:12:5:"),
            Some(("src/x.rs".to_string(), 12, 5))
        );
        assert_eq!(
            at("thread 'a' panicked at src/x.rs:12:5: password=hunter2"),
            Some(("src/x.rs".to_string(), 12, 5)),
            "the message is dropped"
        );
        for dropped in [
            "thread 'a' panicked at 'password=hunter2', src/x.rs:1:1",
            "thread 'a' panicked at src/x=y.rs:1:1:",
            "thread 'a' panicked at src/x.rs:1:1:\tsecret",
            "thread 'a' panicked at src/x.rs:one:1:",
            "thread 'a' panicked at src/x.rs:+1:1:",
            "no panic here",
        ] {
            assert_eq!(at(dropped), None, "{dropped:?}");
        }
    }

    #[test]
    fn a_failed_step_with_a_token_or_a_tab_is_dropped() {
        let token = format!("gh{}_{}", "s", "Zx9".repeat(12));
        let job = json!({"html_url": "https://github.com/o/r/actions/runs/5/job/11", "steps": [
            {"name": "Set up job", "conclusion": "success"},
            {"name": "Run cargo nextest run", "conclusion": "failure"},
            {"name": format!("deploy with {token}"), "conclusion": "failure"},
            {"name": "SECRET\tvalue", "conclusion": "failure"},
            {"name": "TOKEN=abc", "conclusion": "failure"},
            {"name": "x".repeat(MAX_STEP + 1), "conclusion": "failure"}]});
        assert_eq!(failed_steps(&job), ["Run cargo nextest run"]);
        assert_eq!(log_url(&job).as_deref(), Some("https://github.com/o/r/actions/runs/5/job/11"));
        assert_eq!(log_url(&json!({"html_url": "https://u:p@x.test/a b"})), None);
        assert!(failed_steps(&json!({})).is_empty());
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

    #[test]
    fn a_read_is_cleared_only_when_its_worst_case_keeps_the_reserve() {
        let pools = |rest: u64| {
            vec![Pool { name: "rest".into(), limit: 5000, remaining: rest, reset: 1_797_002_411 }]
        };
        assert_eq!(WORST_CASE, 22, "the check runs, a job and a log read for 10 jobs, the runners");
        let bg = |rest: u64| may_spend_up_to(&pools(rest), WORST_CASE, Caller::Background, NOW);
        let key = |rest: u64| may_spend_up_to(&pools(rest), WORST_CASE, Caller::KeyRun, NOW);
        assert!(bg(1500 + WORST_CASE).is_ok());
        let why = bg(1500 + WORST_CASE - 1).unwrap_err();
        assert!(why.contains("may send up to 22 REST requests"), "{why}");
        assert!(why.ends_with("nothing was sent"), "{why}");
        assert!(bg(1501).is_err());
        assert!(bg(1500).unwrap_err().contains("the shared GitHub budget is spent"));
        assert!(key(WORST_CASE).is_ok() && key(WORST_CASE - 1).is_err());
    }

    #[test]
    fn a_pass_never_sends_more_than_it_was_cleared_for() {
        let mut spend = Spend { cleared: 2, sent: 0 };
        assert!(spend.take() && spend.take());
        assert!(!spend.take() && !spend.take());
        assert_eq!(spend.sent, 2);
    }
}
