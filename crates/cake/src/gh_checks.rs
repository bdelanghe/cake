//! `cake gh checks`: why a commit's checks failed, or why they wait, read in one pass instead of
//! `gh run list --commit`, `gh api .../actions/jobs/{id}` and `gh api .../actions/runners` by
//! hand.
//!
//! `cake gh checks --github-repo o/r --head <40-hex sha> [--for background|key-run] [--github gh]
//! [--json]`. It prints only these, never text from GitHub or a log:
//! - each check run on the commit: its numeric id, and its status and conclusion, each matched
//!   against GitHub's fixed list ([`STATUSES`], [`CONCLUSIONS`]); a value outside the list prints
//!   `unknown`, never the value;
//! - a failed Actions job: the numbers of its failed steps, and the job's URL, built from the
//!   repository cake was given and the numeric run and job ids;
//! - a queued Actions job: its URL, built the same way, how many labels it asks for, and how many
//!   of the repository's registered runners carry them all, are online and are idle;
//! - counts, and the head SHA it was given (40 hex digits).
//!
//! Names are dropped: no check, step, label or runner name is printed, and no log is read. A
//! person reads them, and the full log, at the job URL under their own access.
//!
//! What it echoes, exactly: the repository and head the caller gave (the head in `head` and the
//! text header, both in each job URL, and both in the error for a failed check-runs read, which
//! names the path it asked for); GitHub's numeric ids and counts, as GitHub gives them; status
//! and conclusion from the fixed lists, or `unknown`; and failed step numbers. These are not
//! treated as secret: by ruling, the repository name and commit id the caller typed, and
//! GitHub's numeric ids and counts, are not secret sources, so a secret typed as `--github-repo`
//! or `--head`, or a number GitHub returned as an id or count, is printed as given. A refused
//! `--github-repo`, `--head` or `--for` value is not echoed; a failed rate-limit, job or runners
//! read echoes nothing; and no body or error text from GitHub or gh is printed.
//!
//! It reads only, through REST, and spends only under `cake budget`'s rule, as `cake gh read`
//! does (gh_read.rs): `GET /rate_limit` first, and a read is cleared only when the REST pool
//! covers its worst case, [`WORST_CASE`] requests, with every one of them passing that rule; a
//! background read that would cut into the reserve is refused before anything is sent, exit 75.
//! The pass never sends more than it was cleared for: past that it stops and says what it read.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;
use crate::gh_read::{REFUSED, may_spend};

/// At most this many jobs read in one pass (a failed or a queued job).
pub const MAX_JOB_READS: usize = 10;
/// The most REST requests one pass may send, cleared before the first: the check runs, a job
/// read for each of at most [`MAX_JOB_READS`] jobs, and the runners.
pub const WORST_CASE: u64 = 1 + MAX_JOB_READS as u64 + 1;
/// A check run's status, as GitHub defines it. Anything else is `unknown`.
pub const STATUSES: [&str; 6] =
    ["queued", "in_progress", "completed", "waiting", "requested", "pending"];
/// A check run's conclusion, as GitHub defines it. Anything else is `unknown`.
pub const CONCLUSIONS: [&str; 9] = [
    "success",
    "failure",
    "neutral",
    "cancelled",
    "skipped",
    "timed_out",
    "action_required",
    "stale",
    "startup_failure",
];
/// What a value outside GitHub's list prints as.
const UNKNOWN: &str = "unknown";
/// Said after the text answer.
const NOTE: &str = "cake prints no names and reads no logs: only ids, step numbers, status and \
                    conclusion from GitHub's fixed lists, counts, and job URLs it builds; the \
                    names and the full log are at the job URL";

/// `--head`: a full commit SHA, 40 hex digits, lowercased. Anything else is refused, unechoed.
pub fn head_sha(sha: &str) -> Result<String> {
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--head takes a commit's full 40-hex SHA; the value given is not one (not echoed)");
    }
    Ok(sha.to_ascii_lowercase())
}

/// `--github-repo`: owner and name, each 1 to 100 of `[A-Za-z0-9_.-]`, as GitHub allows. The
/// job URLs are built from these. Anything else is refused, unechoed.
pub fn repo_parts(repo: &str) -> Result<(String, String)> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    };
    match repo.split_once('/') {
        Some((owner, name)) if ok(owner) && ok(name) => Ok((owner.to_string(), name.to_string())),
        _ => bail!(
            "--github-repo takes owner/name, each 1 to 100 of [A-Za-z0-9_.-]; the value given is \
             not one (not echoed)"
        ),
    }
}

/// `value` when it is a string in `list`; null when it is null; else `unknown`.
fn one_of(value: &Value, list: &[&str]) -> Value {
    match value {
        Value::Null => Value::Null,
        v => json!(v.as_str().filter(|s| list.contains(s)).unwrap_or(UNKNOWN)),
    }
}

/// The check runs of a `GET .../commits/{sha}/check-runs` answer: the numeric id, the status and
/// conclusion matched against GitHub's lists, and whether GitHub Actions ran it (only then is the
/// id a job's id). No name, output or URL is taken.
pub fn checks(v: &Value) -> Vec<Value> {
    v["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            json!({
                "id": c["id"].as_u64(),
                "status": one_of(&c["status"], &STATUSES),
                "conclusion": one_of(&c["conclusion"], &CONCLUSIONS),
                "actions": c["app"]["slug"] == "github-actions",
            })
        })
        .collect()
}

/// A check that failed: its steps are worth reading.
fn failed(c: &Value) -> bool {
    matches!(c["conclusion"].as_str(), Some("failure" | "timed_out"))
}

/// A check that waits for a runner.
fn queued(c: &Value) -> bool {
    c["status"] == "queued"
}

/// The URL of a job's page, where a person reads its names and full log on GitHub under their
/// own access, built from the repository cake was given and the numeric run and job ids.
pub fn job_url(owner: &str, name: &str, run_id: u64, job_id: u64) -> String {
    format!("https://github.com/{owner}/{name}/actions/runs/{run_id}/job/{job_id}")
}

/// The numbers of a job's failed steps (`steps[].number` where the conclusion is `failure`, from
/// a `GET .../actions/jobs/{id}` answer). Never their names.
pub fn failed_steps(job: &Value) -> Vec<u64> {
    let steps = job["steps"].as_array().into_iter().flatten();
    steps
        .filter(|s| s["conclusion"] == "failure")
        .filter_map(|s| s["number"].as_u64())
        .collect()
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
/// `asks` (case aside): how many are registered, online and idle, and whether an idle one has
/// them all. Counts only: no runner name or label.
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
    let idle = online.iter().filter(|r| r["busy"] == false).count();
    json!({
        "registered": matching.len(),
        "online": online.len(),
        "idle": idle,
        "idle_runner_has_all_labels": idle > 0,
    })
}

/// What one pass read: each job read by its id (none when the read failed), the runners (not
/// read: `None`; read and failed: `Some(None)`), and where it stopped, if it did.
pub struct Read {
    pub jobs: Vec<(u64, Option<Value>)>,
    pub runners: Option<Option<Value>>,
    pub stopped_before: Option<&'static str>,
}

/// The whole answer, built only from numbers, booleans, GitHub's fixed lists, URLs built here,
/// the head SHA given, and cake's own words.
pub fn answer(owner: &str, name: &str, head: &str, runs: &Value, read: &Read) -> Value {
    let mut out = checks(runs);
    for c in out.iter_mut() {
        let Some(id) = c["id"].as_u64() else { continue };
        let Some((_, job)) = read.jobs.iter().find(|(j, _)| *j == id) else { continue };
        c["job_read"] = json!(job.is_some());
        let Some(job) = job else { continue };
        if let Some(run_id) = job["run_id"].as_u64() {
            c["url"] = json!(job_url(owner, name, run_id, id));
        }
        if failed(c) {
            c["failed_steps"] = json!(failed_steps(job));
            continue;
        }
        let asks: Vec<String> = job["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        c["labels_asked"] = json!(asks.len());
        if let Some(runners) = &read.runners {
            c["runners_read"] = json!(runners.is_some());
            if let Some(r) = runners {
                c["runners"] = runners_for(&asks, r);
            }
        }
    }
    let mut a = json!({
        "head": head,
        "total_count": runs["total_count"].as_u64(),
        "checks": out,
    });
    if let Some(s) = read.stopped_before {
        a["stopped_before"] = json!(s);
    }
    a
}

/// One check as a line of text, and the lines under it.
fn text(c: &Value) -> Vec<String> {
    let mut lines = vec![];
    let line = format!(
        "check {}: {} {} {}",
        c["id"].as_u64().map_or("?".to_string(), |i| i.to_string()),
        c["status"].as_str().unwrap_or("-"),
        c["conclusion"].as_str().unwrap_or("-"),
        c["url"].as_str().unwrap_or("")
    );
    lines.push(line.trim_end().to_string());
    if c["job_read"] == false {
        lines.push("  job not read: the read failed".to_string());
    }
    if let Some(steps) = c["failed_steps"].as_array() {
        let n: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
        let n = if n.is_empty() { "none numbered".to_string() } else { n.join(", ") };
        lines.push(format!("  failed steps (numbers): {n}"));
    }
    if let Some(asked) = c["labels_asked"].as_u64() {
        let r = &c["runners"];
        let runners = if c["runners_read"] == false {
            "runners not read: the read failed".to_string()
        } else if r.is_object() {
            format!(
                "{} registered runner(s) carry them all, {} online, {} idle; an idle runner has \
                 them all: {}",
                r["registered"],
                r["online"],
                r["idle"],
                if r["idle_runner_has_all_labels"] == true { "yes" } else { "no" }
            )
        } else {
            "runners not read".to_string()
        };
        lines.push(format!("  asks for {asked} label(s); {runners}"));
    }
    lines
}

/// `cake gh checks ...`: the status to exit with.
pub fn main(args: &[String], now: u64, as_json: bool) -> Result<i32> {
    let flag = |name: &str| -> Option<String> {
        args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).last()
    };
    let (owner, name) = repo_parts(&flag("--github-repo").unwrap_or_default())?;
    let head = head_sha(&flag("--head").unwrap_or_default())?;
    let who = match flag("--for").as_deref() {
        None | Some("background") => budget::Caller::Background,
        Some("key-run") => budget::Caller::KeyRun,
        Some(_) => {
            bail!("--for takes `background` or `key-run`; the value given is neither (not echoed)")
        }
    };
    let url = cake_gh::client::base(flag("--github").as_deref());
    // a rate limit that cannot be read is not taken as room left
    let pools = budget::read(&url).map_err(|_| {
        anyhow!("cake gh checks: could not read GitHub's rate limit; nothing was sent")
    })?;
    // cleared once, for the worst case, before the first request; never more is sent
    if let Err(why) = may_spend_up_to(&pools, WORST_CASE, who, now) {
        eprintln!("cake gh checks: {why}");
        return Ok(REFUSED);
    }
    let mut spend = Spend { cleared: WORST_CASE, sent: 0 };
    let client = cake_gh::client::Client::ambient(&url);
    spend.take();
    let path = format!("/repos/{owner}/{name}/commits/{head}/check-runs?per_page=100");
    let runs = crate::gh_get(&client, &path)
        .map_err(|_| anyhow!("cake gh checks: GET {path} failed; nothing more was read"))?;
    let mut read = Read { jobs: vec![], runners: None, stopped_before: None };
    let mut waiting = false;
    for c in checks(&runs).iter().filter(|c| c["actions"] == true && (failed(c) || queued(c))) {
        let Some(id) = c["id"].as_u64() else { continue };
        if read.jobs.len() == MAX_JOB_READS {
            break;
        }
        if !spend.take() {
            read.stopped_before = Some("jobs");
            break;
        }
        let job = crate::gh_get(&client, &format!("/repos/{owner}/{name}/actions/jobs/{id}")).ok();
        waiting |= queued(c) && job.is_some();
        read.jobs.push((id, job));
    }
    if waiting && !spend.take() {
        read.stopped_before.get_or_insert("runners");
    } else if waiting {
        let path = format!("/repos/{owner}/{name}/actions/runners?per_page=100");
        read.runners = Some(crate::gh_get(&client, &path).ok());
    }
    let a = answer(&owner, &name, &head, &runs, &read);
    if as_json {
        println!("{a}");
        return Ok(0);
    }
    println!("head {head}: {} check run(s)", a["total_count"]);
    for c in a["checks"].as_array().into_iter().flatten() {
        for line in text(c) {
            println!("{line}");
        }
    }
    println!("({NOTE})");
    if let Some(s) = read.stopped_before {
        println!(
            "stopped before the {s}: it would send more than the {WORST_CASE} REST requests the \
             budget was cleared for; what was read is above"
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::{Caller, Pool};

    const NOW: u64 = 1_797_001_911;

    /// A token, built at run time so no whole token sits in the source.
    fn token() -> String {
        format!("gh{}_{}", "p", "Qx7kZw9v".repeat(5))
    }

    #[test]
    fn only_a_full_sha_is_a_head_and_a_refused_one_is_not_echoed() {
        let sha = "AB".repeat(20);
        assert_eq!(head_sha(&sha).unwrap(), "ab".repeat(20));
        assert!(head_sha("abc1234").is_err());
        assert!(head_sha("main").is_err());
        assert!(head_sha(&"g".repeat(40)).is_err());
        let why = format!("{:#}", head_sha(&token()).unwrap_err());
        assert!(!why.contains(&token()) && why.contains("not echoed"), "{why}");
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
    fn each_check_run_gives_its_numeric_id_and_its_state_from_githubs_lists_only() {
        let v = json!({"total_count": 3, "check_runs": [
            {"id": 11, "name": "test", "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"},
             "html_url": "https://github.com/o/r/actions/runs/5/job/11", "output": {"title": "t"}},
            {"id": 12, "name": "codex", "status": "queued", "conclusion": null, "app": {"slug": "other"}},
            {"id": "13", "name": "x", "status": "hunter2", "conclusion": 7, "app": {"slug": "github-actions"}}]});
        let c = checks(&v);
        assert_eq!(c[0], json!({"id": 11, "status": "completed", "conclusion": "failure", "actions": true}));
        assert_eq!(c[1], json!({"id": 12, "status": "queued", "conclusion": null, "actions": false}));
        assert_eq!(c[2], json!({"id": null, "status": "unknown", "conclusion": "unknown", "actions": true}));
        assert!(failed(&c[0]) && !queued(&c[0]) && queued(&c[1]));
        for s in STATUSES {
            assert_eq!(one_of(&json!(s), &STATUSES), json!(s));
        }
        for s in CONCLUSIONS {
            assert_eq!(one_of(&json!(s), &CONCLUSIONS), json!(s));
        }
        assert_eq!(one_of(&json!("Completed"), &STATUSES), json!("unknown"));
    }

    #[test]
    fn a_job_url_is_built_from_numeric_ids_and_the_given_repo_only() {
        assert_eq!(job_url("o", "r", 5, 11), "https://github.com/o/r/actions/runs/5/job/11");
        assert_eq!(repo_parts("o-1/r.x_y").unwrap(), ("o-1".to_string(), "r.x_y".to_string()));
        let tok = token();
        let with_token = format!("a/b?token={tok}");
        for bad in ["o/r x", "o/r?a=b", "o@x/r", "o/r/s", "/r", "o/", with_token.as_str()] {
            let why = format!("{:#}", repo_parts(bad).unwrap_err());
            assert!(!why.contains(bad) && !why.contains(&tok), "{why}");
        }
        let runs = json!({"check_runs": [
            {"id": 11, "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}},
            {"id": 12, "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}}]});
        let job = |run_id: Value| json!({"run_id": run_id, "html_url": "https://example.invalid/x"});
        let read = Read {
            jobs: vec![(11, Some(job(json!(5)))), (12, Some(job(json!("5"))))],
            runners: None,
            stopped_before: None,
        };
        let a = answer("o", "r", "h", &runs, &read);
        assert_eq!(a["checks"][0]["url"], "https://github.com/o/r/actions/runs/5/job/11");
        assert_eq!(a["checks"][1]["url"], Value::Null, "a run id that is not a number gives no URL");
    }

    #[test]
    fn a_failed_step_gives_its_number_never_its_name() {
        let job = json!({"steps": [
            {"number": 1, "name": "Set up job", "conclusion": "success"},
            {"number": 3, "name": "pw-ok-1234", "conclusion": "failure"},
            {"number": "4", "name": "x", "conclusion": "failure"},
            {"number": 6, "name": token(), "conclusion": "failure"}]});
        assert_eq!(failed_steps(&job), [3, 6]);
        assert!(failed_steps(&json!({})).is_empty());
    }

    #[test]
    fn a_failed_read_says_so_with_a_flag_and_no_text() {
        let runs = json!({"check_runs": [
            {"id": 11, "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}},
            {"id": 12, "status": "queued", "conclusion": null, "app": {"slug": "github-actions"}}]});
        let job = json!({"run_id": 5, "labels": ["self-hosted"]});
        let read = Read {
            jobs: vec![(11, None), (12, Some(job))],
            runners: Some(None),
            stopped_before: Some("runners"),
        };
        let a = answer("o", "r", "h", &runs, &read);
        assert_eq!(a["checks"][0]["job_read"], false);
        assert_eq!(a["checks"][1]["runners_read"], false);
        assert_eq!(a["stopped_before"], "runners");
        assert_eq!(text(&a["checks"][0])[1], "  job not read: the read failed");
    }

    /// Every string value in `v` at any depth, with the key it sits under (an array item keeps
    /// its array's key; keys are cake's own).
    fn strings(v: &Value, key: &str, out: &mut Vec<(String, String)>) {
        match v {
            Value::String(s) => out.push((key.to_string(), s.clone())),
            Value::Array(a) => a.iter().for_each(|x| strings(x, key, out)),
            Value::Object(o) => o.iter().for_each(|(k, x)| strings(x, k, out)),
            _ => {}
        }
    }

    #[test]
    fn the_json_answer_holds_only_numbers_booleans_enum_values_the_built_url_and_the_sha() {
        let tok = token();
        let split = "ghp_ab12-cd34.ef56:gh78/ij90(kl12) mn34";
        let tainted = |s: &str| format!("{s} hunter2 {tok} {split}");
        let runs = json!({"total_count": 3, "check_runs": [
            {"id": 11, "name": tainted("unit"), "status": "completed", "conclusion": "failure",
             "app": {"slug": "github-actions"}, "html_url": tainted("https://example.com/"),
             "details_url": tainted("u"), "output": {"title": tainted("t"), "summary": tainted("s"), "text": tainted("x")}},
            {"id": 12, "name": tainted("nix"), "status": "queued", "conclusion": null, "app": {"slug": "github-actions"}},
            {"id": 13, "name": tainted("n"), "status": tainted("s"), "conclusion": tainted("c"), "app": {"slug": tainted("a")}}]});
        let job = json!({"run_id": 5, "html_url": tainted("https://example.com/"), "labels": ["self-hosted", tainted("l")],
            "steps": [{"number": 3, "name": tainted("step"), "conclusion": "failure"}]});
        let runners = json!({"runners": [
            {"name": tainted("box"), "status": "online", "busy": false,
             "labels": [{"name": "self-hosted"}, {"name": tainted("l")}]}]});
        // A plain repo and SHA, then hostile ones: a repo whose parts are shaped like tokens yet
        // are valid components, and a 40-hex SHA, all built at run time.
        let hostile_name = format!("{}_{}", "github_pat", "11AbCd9z".repeat(10));
        let hostile_sha = "0f1e2d3c4b5a6978".repeat(3)[..40].to_string();
        let cases = [
            ("o".to_string(), "r".to_string(), "a".repeat(40)),
            (tok.clone(), hostile_name, hostile_sha),
        ];
        for (owner, name, sha) in cases {
            assert!(repo_parts(&format!("{owner}/{name}")).is_ok(), "{owner}/{name} is valid");
            assert_eq!(head_sha(&sha).unwrap(), sha);
            let read = Read {
                jobs: vec![(11, Some(job.clone())), (12, Some(job.clone()))],
                runners: Some(Some(runners.clone())),
                stopped_before: Some("jobs"),
            };
            let a = answer(&owner, &name, &sha, &runs, &read);
            let mut all = vec![];
            strings(&a, "", &mut all);
            let prefix = format!("https://github.com/{owner}/{name}/actions/runs/");
            let built = |s: &str| {
                s.strip_prefix(prefix.as_str()).and_then(|r| r.split_once("/job/")).is_some_and(
                    |(run, job)| {
                        [run, job]
                            .iter()
                            .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
                    },
                )
            };
            let mut urls = 0;
            for (key, s) in &all {
                match key.as_str() {
                    "head" => assert_eq!(*s, sha, "{a}"),
                    "url" => {
                        assert!(built(s), "{s:?} in {a}");
                        urls += 1;
                    }
                    _ => {
                        let ok = STATUSES.contains(&s.as_str())
                            || CONCLUSIONS.contains(&s.as_str())
                            || [UNKNOWN, "jobs", "runners"].contains(&s.as_str());
                        assert!(ok, "{key}: {s:?} in {a}");
                    }
                }
            }
            assert_eq!(all.iter().filter(|(k, _)| k == "head").count(), 1, "{a}");
            assert_eq!(urls, 2, "{a}");
            assert_eq!(a["checks"][0]["failed_steps"], json!([3]));
            assert_eq!(a["checks"][1]["labels_asked"], 2);
            assert_eq!(a["checks"][1]["runners"]["idle"], 1);
            assert_eq!(
                (a["checks"][2]["status"].clone(), a["checks"][2]["conclusion"].clone()),
                (json!("unknown"), json!("unknown"))
            );
            let printed: String = a["checks"].as_array().unwrap().iter().flat_map(text).collect();
            for part in ["hunter2", "ab12", "cd34", "mn34", "example.com"] {
                assert!(!printed.contains(part) && !a.to_string().contains(part), "{part}: {a}");
            }
            if owner == "o" {
                assert!(!printed.contains(&tok) && !a.to_string().contains(&tok), "{a}");
            }
        }
    }

    #[test]
    fn b7_a_malformed_count_or_id_comes_out_null_and_its_raw_text_is_not_printed() {
        let tok = token();
        let huge: Value = serde_json::from_str("18446744073709551616").unwrap();
        let bigger: Value = serde_json::from_str("1e30").unwrap();
        let bad = [json!(-1), json!(tok), json!(2.5), huge, bigger];
        for v in bad {
            let runs = json!({"total_count": v, "check_runs": [
                {"id": v, "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}},
                {"id": 11, "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}}]});
            let job = json!({"run_id": v, "steps": [{"number": v, "conclusion": "failure"}]});
            let read = Read {
                jobs: vec![(11, Some(job))],
                runners: None,
                stopped_before: None,
            };
            let a = answer("o", "r", "h", &runs, &read);
            assert_eq!(a["total_count"], Value::Null, "{v}: {a}");
            assert_eq!(a["checks"][0]["id"], Value::Null, "{v}: {a}");
            assert_eq!(a["checks"][1]["url"], Value::Null, "{v}: {a}");
            assert_eq!(a["checks"][1]["failed_steps"], json!([]), "{v}: {a}");
            let printed: String = a["checks"].as_array().unwrap().iter().flat_map(text).collect();
            assert!(printed.starts_with("check ?: completed failure"), "{printed}");
            for raw in ["-1", tok.as_str(), "2.5", "18446744073709551616", "1e30", "1e+30"] {
                assert!(!printed.contains(raw) && !a.to_string().contains(raw), "{raw}: {a}");
            }
        }
    }

    #[test]
    fn b9_a_repo_part_is_accepted_only_inside_the_allowed_set_and_length() {
        let at_limit = "a".repeat(100);
        let full = format!("{at_limit}/{at_limit}");
        for good in ["A/z", "Z/a", "0/9", "_/-", "./.", "a.b-c_d/0", full.as_str()] {
            let (o, n) = repo_parts(good).unwrap();
            assert_eq!(format!("{o}/{n}"), good);
        }
        let over = "b".repeat(101);
        let long_owner = format!("{over}/r");
        let long_name = format!("o/{over}");
        let mut bad = vec![long_owner, long_name];
        for c in ["@", "[", "`", "{", ":", "~", " ", "/", "%", "\u{430}", "\n"] {
            bad.push(format!("o{c}x/r"));
            bad.push(format!("o/r{c}x"));
        }
        bad.extend(["o/r/s", "/r", "o/", "o", ""].map(String::from));
        for b in &bad {
            let why = format!("{:#}", repo_parts(b).unwrap_err());
            assert!(why.contains("(not echoed)"), "{why}");
            assert!(b.len() < 3 || !why.contains(b.as_str()), "{b:?} in {why}");
        }
    }

    #[test]
    fn b15_a_malformed_answer_shape_gives_empty_or_null_fields_and_no_panic() {
        let tok = token();
        // No panic is reachable here: Value indexing yields null. The nearest path, an answer of
        // the wrong shape, gives no checks and no fields, and none of its text.
        let wrong = [
            json!(tok),
            json!([tok]),
            json!({"check_runs": tok}),
            json!({"check_runs": {"0": tok}}),
            json!(null),
        ];
        for runs in wrong {
            assert!(checks(&runs).is_empty(), "{runs}");
            let none = Read { jobs: vec![], runners: None, stopped_before: None };
            let a = answer("o", "r", "h", &runs, &none);
            assert_eq!(a["checks"], json!([]));
            assert!(!a.to_string().contains(&tok), "{a}");
        }
        for job in [json!({"steps": tok}), json!({"steps": [tok, 1, null]}), json!(tok)] {
            assert!(failed_steps(&job).is_empty(), "{job}");
        }
        let wrong = [json!(tok), json!({"runners": tok}), json!({"runners": [tok, {"labels": tok}]})];
        for runners in wrong {
            let r = runners_for(&["self-hosted".to_string()], &runners);
            assert_eq!((r["registered"].clone(), r["idle"].clone()), (json!(0), json!(0)), "{r}");
            assert!(!r.to_string().contains(&tok), "{r}");
        }
        let runs = json!({"check_runs": [
            {"id": 12, "status": "queued", "conclusion": null, "app": {"slug": "github-actions"}}]});
        let job = json!({"run_id": 5, "labels": tok});
        let read = Read {
            jobs: vec![(12, Some(job))],
            runners: Some(Some(json!(tok))),
            stopped_before: None,
        };
        let a = answer("o", "r", "h", &runs, &read);
        assert_eq!(a["checks"][0]["labels_asked"], 0);
        assert!(!a.to_string().contains(&tok), "{a}");
    }

    #[test]
    fn a_runner_matches_only_when_it_has_every_label_asked_and_is_only_counted() {
        let runners = json!({"total_count": 3, "runners": [
            {"name": "a", "status": "online", "busy": true, "labels": [{"name": "self-hosted"}, {"name": "Linux"}, {"name": "nix"}]},
            {"name": "b", "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}, {"name": "nix"}]},
            {"name": "c", "status": "offline", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}, {"name": "nix"}]},
            {"name": "d", "status": "online", "busy": false, "labels": [{"name": "self-hosted"}, {"name": "linux"}]}]});
        let asks = vec!["self-hosted".to_string(), "linux".to_string(), "nix".to_string()];
        assert_eq!(
            runners_for(&asks, &runners),
            json!({"registered": 3, "online": 2, "idle": 1, "idle_runner_has_all_labels": true})
        );
        let hosted = vec!["ubuntu-latest".to_string()];
        assert_eq!(
            runners_for(&hosted, &runners),
            json!({"registered": 0, "online": 0, "idle": 0, "idle_runner_has_all_labels": false})
        );
    }

    #[test]
    fn a_read_is_cleared_only_when_its_worst_case_keeps_the_reserve() {
        let pools = |rest: u64| {
            vec![Pool { name: "rest".into(), limit: 5000, remaining: rest, reset: 1_797_002_411 }]
        };
        assert_eq!(WORST_CASE, 12, "the check runs, a job read for each of 10 jobs, the runners");
        let bg = |rest: u64| may_spend_up_to(&pools(rest), WORST_CASE, Caller::Background, NOW);
        let key = |rest: u64| may_spend_up_to(&pools(rest), WORST_CASE, Caller::KeyRun, NOW);
        assert!(bg(1500 + WORST_CASE).is_ok());
        let why = bg(1500 + WORST_CASE - 1).unwrap_err();
        assert!(why.contains("may send up to 12 REST requests"), "{why}");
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
