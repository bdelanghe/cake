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
//! does (gh_read.rs): `GET /rate_limit` first, and a read is cleared only when the REST pool
//! covers its worst case, [`WORST_CASE`] requests, with every one of them passing that rule; a
//! background read that would cut into the reserve is refused before anything is sent, exit 75.
//! The pass never sends more than it was cleared for: past that it stops and says what it read.
//!
//! Every log line and failing test name is passed through [`redact`] before it is printed or put
//! in JSON: tokens, keys, passwords and URL userinfo are masked as `[redacted]`. This is best
//! effort, by pattern; it is not a guarantee that a log holds no secret.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;
use crate::gh_read::{REFUSED, may_spend, owner_name};

/// At most this many lines of one failed job's log.
pub const MAX_LOG_LINES: usize = 60;
/// At most this many job reads (a failed job's log, a queued job's labels) in one pass.
pub const MAX_JOB_READS: usize = 10;
/// The most REST requests one pass may send, cleared before the first: the check runs, a job
/// read and a log read for each of at most [`MAX_JOB_READS`] jobs, and the runners.
pub const WORST_CASE: u64 = 1 + 2 * MAX_JOB_READS as u64 + 1;
/// What a masked secret reads as.
const REDACTED: &str = "[redacted]";
/// A `key=value` or `key: value` whose key has one of these (case aside) has its value masked.
const SECRET_KEYS: [&str; 9] =
    ["token", "secret", "password", "passwd", "api_key", "apikey", "private", "credential", "auth"];
/// Said with every excerpt, in the text and the JSON.
const REDACTION: &str = "log excerpts and test names are redacted, best effort";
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
/// when there are more. A log with no marked line gives its last lines. Every line is redacted
/// first, so the test names are too.
pub fn excerpt(log: &str) -> (Vec<String>, Vec<(usize, String)>) {
    let mut pem = false;
    let lines: Vec<String> = log.lines().map(|l| redact(&plain(l), &mut pem)).collect();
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

/// One log line, or a test name, with what looks like a secret masked as `[redacted]`, the key
/// name kept: GitHub, AWS and Stripe keys; `Bearer` and `Authorization:` values; the values of
/// `KEY=value`, `key: value` and `"key": "value"` pairs whose key names a token, secret, password,
/// private key, credential or auth; the userinfo of a `scheme://user:pass@host` URL; and a run of
/// 32 or more base64 or hex characters right after `=` or `:`. A line of a PEM private key block
/// is masked whole; `pem` carries whether the line before was inside one. Best effort, by
/// pattern: it masks what it recognises, no more.
pub fn redact(line: &str, pem: &mut bool) -> String {
    if *pem || (line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----")) {
        *pem = !(line.contains("-----END ") && line.contains("PRIVATE KEY-----"));
        return REDACTED.to_string();
    }
    let line = userinfo(line);
    let line = known_tokens(&line);
    let line = after_word(&line, "bearer ", |c| c.is_ascii_whitespace() || c == b'"' || c == b'\'');
    let line = after_word(&line, "authorization:", |c| c == b'"' || c == b'\'');
    let line = key_values(&line);
    high_entropy(&line)
}

/// `line` with each byte range of `spans` (in order, not overlapping) replaced by `[redacted]`.
fn mask(line: &str, spans: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    for &(from, to) in spans {
        out.push_str(&line[at..from]);
        out.push_str(REDACTED);
        at = to;
    }
    out.push_str(&line[at..]);
    out
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The userinfo of each `scheme://userinfo@host` masked.
fn userinfo(line: &str) -> String {
    let b = line.as_bytes();
    let mut spans = vec![];
    let mut from = 0;
    while let Some(at) = line[from..].find("://") {
        let start = from + at + 3;
        let end = start
            + b[start..]
                .iter()
                .take_while(|&&c| !c.is_ascii_whitespace() && !b"/?#\"'<>".contains(&c))
                .count();
        if let Some(a) = line[start..end].rfind('@')
            && a > 0
        {
            spans.push((start, start + a));
        }
        from = end;
    }
    mask(line, &spans)
}

/// GitHub tokens (`gh[pousr]_` and `github_pat_`), AWS access keys (`AKIA`) and Stripe secret and
/// restricted keys (`sk_` and `rk_`, live or test) masked.
fn known_tokens(line: &str) -> String {
    let b = line.as_bytes();
    let mut spans = vec![];
    let mut i = 0;
    while i < b.len() {
        match token_at(b, i) {
            Some(end) => {
                spans.push((i, end));
                i = end;
            }
            None => i += 1,
        }
    }
    mask(line, &spans)
}

/// The end of a known kind of token that starts at `i`, if one does.
fn token_at(b: &[u8], i: usize) -> Option<usize> {
    let rest = &b[i..];
    let run = |from: usize, ok: fn(u8) -> bool| {
        from + rest[from..].iter().take_while(|&&c| ok(c)).count()
    };
    if rest.len() > 4 && rest.starts_with(b"gh") && b"pousr".contains(&rest[2]) && rest[3] == b'_' {
        let end = run(4, |c| c.is_ascii_alphanumeric());
        if end - 4 >= 20 {
            return Some(i + end);
        }
    }
    if rest.starts_with(b"github_pat_") {
        let end = run(11, is_word);
        if end - 11 >= 20 {
            return Some(i + end);
        }
    }
    if rest.starts_with(b"AKIA") {
        let end = run(4, |c| c.is_ascii_digit() || c.is_ascii_uppercase());
        if end - 4 >= 16 {
            return Some(i + end);
        }
    }
    // a word boundary before a Stripe key, so a test named `disk_test_x` keeps its name
    let stripe = ["sk_live_", "sk_test_", "rk_live_", "rk_test_"];
    if (i == 0 || !is_word(b[i - 1])) && stripe.iter().any(|p| rest.starts_with(p.as_bytes())) {
        let end = run(8, is_word);
        if end > 8 {
            return Some(i + end);
        }
    }
    None
}

/// The value after each `word` (lower case; matched case aside, then any spaces) masked, up to
/// the first byte `stop` says ends it.
fn after_word(line: &str, word: &str, stop: fn(u8) -> bool) -> String {
    let lower = line.to_ascii_lowercase();
    let b = line.as_bytes();
    let mut spans = vec![];
    let mut from = 0;
    while let Some(at) = lower[from..].find(word) {
        let start = from + at + word.len();
        let start = start + b[start..].iter().take_while(|&&c| c == b' ').count();
        let end = start + b[start..].iter().take_while(|&&c| !stop(c)).count();
        if end > start {
            spans.push((start, end));
        }
        from = end;
    }
    mask(line, &spans)
}

/// The values of `KEY=value`, `key: value` and `"key": "value"` pairs whose key has one of
/// [`SECRET_KEYS`] masked. A quoted value is masked to its closing quote; a bare one to the next
/// space, comma, semicolon, quote or closing bracket. `==`, `!=`, `::` and `://` are not pairs.
fn key_values(line: &str) -> String {
    let b = line.as_bytes();
    let mut spans = vec![];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        let prev = if i > 0 { Some(b[i - 1]) } else { None };
        let pair = match c {
            b'=' => next != Some(b'=') && !prev.is_some_and(|p| b"=!<>".contains(&p)),
            b':' => !matches!(next, Some(b':' | b'/')) && prev != Some(b':'),
            _ => false,
        };
        if !pair {
            i += 1;
            continue;
        }
        let mut k = i;
        while k > 0 && b[k - 1] == b' ' {
            k -= 1;
        }
        if k > 0 && (b[k - 1] == b'"' || b[k - 1] == b'\'') {
            k -= 1;
        }
        let key_end = k;
        while k > 0 && (is_word(b[k - 1]) || b[k - 1] == b'.' || b[k - 1] == b'-') {
            k -= 1;
        }
        let key = line[k..key_end].to_ascii_lowercase();
        if !SECRET_KEYS.iter().any(|s| key.contains(s)) {
            i += 1;
            continue;
        }
        let mut v = i + 1;
        while v < b.len() && b[v] == b' ' {
            v += 1;
        }
        let (start, end) = match b.get(v) {
            Some(&(q @ (b'"' | b'\''))) => {
                let close = b[v + 1..].iter().position(|&c| c == q).map_or(b.len(), |p| v + 1 + p);
                (v + 1, close)
            }
            _ => {
                let bare = b[v..]
                    .iter()
                    .take_while(|&&c| !c.is_ascii_whitespace() && !b",;})]\"'".contains(&c))
                    .count();
                (v, v + bare)
            }
        };
        if end > start && !line[start..].starts_with(REDACTED) {
            spans.push((start, end));
        }
        i = end.max(i + 1);
    }
    mask(line, &spans)
}

/// A run of 32 or more base64 or hex characters, with a digit and a letter in it, right after
/// `=` or `:` (and any spaces and an opening quote) masked.
fn high_entropy(line: &str) -> String {
    let b = line.as_bytes();
    let b64 = |c: u8| c.is_ascii_alphanumeric() || b"+/_-".contains(&c);
    let mut spans = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'=' && b[i] != b':' {
            i += 1;
            continue;
        }
        let mut s = i + 1;
        while s < b.len() && b[s] == b' ' {
            s += 1;
        }
        if s < b.len() && (b[s] == b'"' || b[s] == b'\'') {
            s += 1;
        }
        let run = b[s..].iter().take_while(|&&c| b64(c)).count();
        let pad = b[s + run..].iter().take_while(|&&c| c == b'=').count();
        let r = &b[s..s + run];
        if run >= 32 && r.iter().any(u8::is_ascii_digit) && r.iter().any(u8::is_ascii_alphabetic) {
            spans.push((s, s + run + pad));
            i = s + run + pad;
        } else {
            i += 1;
        }
    }
    mask(line, &spans)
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
    let excerpts = out.iter().any(|c| c["log"].is_array() || c["failed_tests"].is_array());
    let mut a = json!({
        "repo": repo,
        "head": head,
        "total_count": runs["total_count"],
        "checks": out,
        "redaction": REDACTION,
    });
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
    if excerpts {
        println!("({REDACTION}: `{REDACTED}` marks what looked like a secret)");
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

    /// `redact` on one line, outside a PEM block.
    fn r(line: &str) -> String {
        redact(line, &mut false)
    }

    #[test]
    fn redact_masks_github_aws_and_stripe_keys() {
        // built at run time, so no whole key sits in the source
        let gh = format!("gh{}_{}", "p", "A1b2C3d4".repeat(3));
        let gho = format!("gh{}_{}", "o", "Zz9".repeat(7));
        let pat = format!("github_{}_{}", "pat", "11AB_cd".repeat(4));
        let akia = format!("AK{}{}", "IA", "ABCDEFGH23456789");
        let sk = format!("sk_{}_{}", "live", "abc123");
        let rk = format!("rk_{}_{}", "test", "xyz");
        assert_eq!(r(&format!("using {gh} to fetch")), "using [redacted] to fetch");
        assert_eq!(r(&format!("({gho})")), "([redacted])");
        assert_eq!(r(&format!("pat {pat} end")), "pat [redacted] end");
        assert_eq!(r(&format!("aws {akia} ok")), "aws [redacted] ok");
        assert_eq!(r(&format!("stripe {sk}, {rk}")), "stripe [redacted], [redacted]");
        assert_eq!(r("ghp_short and a_disk_test_name"), "ghp_short and a_disk_test_name");
    }

    #[test]
    fn redact_masks_bearer_and_authorization_values() {
        assert_eq!(
            r("curl -H \"Authorization: token abc123\" https://api.github.com"),
            "curl -H \"Authorization: [redacted]\" https://api.github.com"
        );
        assert_eq!(r("Bearer eyJhbGciOi.payload.sig rest"), "Bearer [redacted] rest");
        assert_eq!(r("authorization: Bearer abc"), "authorization: [redacted]");
    }

    #[test]
    fn redact_masks_the_values_of_secret_keys_and_keeps_the_keys() {
        assert_eq!(r("DB_PASSWORD=hunter2 next"), "DB_PASSWORD=[redacted] next");
        assert_eq!(r("Auth_Token = abc"), "Auth_Token = [redacted]");
        assert_eq!(r("  api_key: abc"), "  api_key: [redacted]");
        assert_eq!(
            r(r#"{"client_secret": "x y", "name": "n"}"#),
            r#"{"client_secret": "[redacted]", "name": "n"}"#
        );
        assert_eq!(r("PRIVATE_KEY_PATH='/k'"), "PRIVATE_KEY_PATH='[redacted]'");
        for kept in ["cake::auth::a_test", "if token == other", "name=n", "error: bad"] {
            assert_eq!(r(kept), kept);
        }
    }

    #[test]
    fn redact_masks_url_userinfo() {
        assert_eq!(
            r("fetching https://deploy:s3cret@example.com/r.git"),
            "fetching https://[redacted]@example.com/r.git"
        );
        let kept = "git@github.com:o/r and https://example.com/a@b";
        assert_eq!(r(kept), kept, "no userinfo: an scp-style remote, an @ in the path");
    }

    #[test]
    fn redact_masks_a_long_random_run_after_a_separator() {
        let hex = "0123456789abcdef".repeat(2) + "01234567";
        assert_eq!(r(&format!("sha: {hex}")), "sha: [redacted]");
        assert_eq!(r(&format!("x=\"{hex}==\"")), "x=\"[redacted]\"");
        let path = "PATH=/home/runner/work/cake/cake/target/debug";
        assert_eq!(r(path), path, "a path has no digit");
        assert_eq!(r("x=short1"), "x=short1");
    }

    #[test]
    fn redact_drops_every_line_of_a_private_key_block() {
        let mut pem = false;
        let lines = [
            "before",
            "-----BEGIN RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEA",
            "-----END RSA PRIVATE KEY-----",
            "after",
        ];
        let out: Vec<String> = lines.iter().map(|l| redact(l, &mut pem)).collect();
        assert_eq!(out, ["before", "[redacted]", "[redacted]", "[redacted]", "after"]);
        assert!(!pem);
    }

    #[test]
    fn redact_is_idempotent_and_reaches_the_test_names() {
        for line in [
            "curl -H \"Authorization: token abc123\" https://api.github.com",
            "DB_PASSWORD=hunter2 next",
            "fetching https://deploy:s3cret@example.com/r.git",
        ] {
            assert_eq!(r(&r(line)), r(line), "{line}");
        }
        let gh = format!("gh{}_{}", "s", "Zx9".repeat(10));
        let log = format!("        FAIL [   0.004s] cake::deploy uses_{gh}\n");
        let (tests, lines) = excerpt(&log);
        assert_eq!(tests, ["cake::deploy uses_[redacted]"]);
        assert!(!lines.iter().any(|(_, t)| t.contains(&gh)), "{lines:?}");
    }
}
