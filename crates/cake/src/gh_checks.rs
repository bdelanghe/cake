//! `cake gh checks`: why a commit's checks failed, or why they wait, read in one pass instead of
//! `gh run list --commit`, `gh api .../actions/jobs/{id}` and `gh api .../actions/runners` by
//! hand.
//!
//! `cake gh checks --github-repo o/r --head <40-hex sha> [--for background|key-run] [--github gh]
//! [--json]`: each check run on the commit (id, name, status, conclusion). For a failed or queued
//! Actions job, a job read (`GET .../actions/jobs/{id}`) gives the job's URL, which cake builds
//! itself from the repository it was given and the numeric run and job ids. A failed job adds the
//! names of its failed steps; a queued one, the runner labels it asks for, and how many of the
//! repository's registered runners carry them, how many are online, and which are idle.
//!
//! It reads no logs. Everything it prints is a number, a URL it builds from numbers and the
//! repository it was given, or a string from GitHub that passed [`safe`]. Every string from
//! GitHub (check names, statuses, conclusions, step names, runner labels and runner names) goes
//! through [`safe`]; a check run's output (title, summary, text) and the URLs GitHub sends are
//! never printed. [`safe`] keeps only short strings of plain characters with no long
//! token-shaped run, so it drops long tokens, but a short secret someone wrote into a check, step
//! or label name could still be printed.
//!
//! It reads only, through REST, and spends only under `cake budget`'s rule, as `cake gh read`
//! does (gh_read.rs): `GET /rate_limit` first, and a read is cleared only when the REST pool
//! covers its worst case, [`WORST_CASE`] requests, with every one of them passing that rule; a
//! background read that would cut into the reserve is refused before anything is sent, exit 75.
//! The pass never sends more than it was cleared for: past that it stops and says what it read.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::budget;
use crate::gh_read::{REFUSED, may_spend, owner_name};

/// At most this many jobs read in one pass (a failed or a queued job).
pub const MAX_JOB_READS: usize = 10;
/// The most REST requests one pass may send, cleared before the first: the check runs, a job
/// read for each of at most [`MAX_JOB_READS`] jobs, and the runners.
pub const WORST_CASE: u64 = 1 + MAX_JOB_READS as u64 + 1;
/// The longest string from GitHub that [`safe`] keeps.
const MAX_SAFE: usize = 120;
/// Said with every answer, in the text and the JSON.
const NOTE: &str = "cake reads no logs; it prints only numeric ids, URLs it builds itself, and \
                    names that pass its filter; the full log is at the job URL";

/// `--head`: a full commit SHA, 40 hex digits, lowercased. A branch name or a short SHA is refused.
pub fn head_sha(sha: &str) -> Result<String> {
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--head takes a commit's full 40-hex SHA, got {sha:?}");
    }
    Ok(sha.to_ascii_lowercase())
}

/// `--github-repo`: owner and name, each 1 to 100 of `[A-Za-z0-9_.-]`, as GitHub allows. The
/// job URLs are built from these.
pub fn repo_parts(repo: &str) -> Result<(String, String)> {
    let (owner, name) = owner_name(repo)?;
    let ok = |s: &str| {
        s.len() <= 100 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    };
    if !ok(owner) || !ok(name) {
        bail!("--github-repo is owner/name of [A-Za-z0-9_.-], got {repo:?}");
    }
    Ok((owner.to_string(), name.to_string()))
}

/// The one filter every string from GitHub passes before it is printed or put in JSON: kept only
/// when it is 1 to 120 of `[A-Za-z0-9 _:./()-]` with no token-shaped run (a run of 16 or more
/// letters and digits with a digit or a capital letter in it, or of 32 or more of any), else
/// dropped whole, never masked. It drops long tokens; a short secret of plain characters passes.
pub fn safe(s: &str) -> Option<String> {
    let plain = |c: u8| c.is_ascii_alphanumeric() || b" _:./()-".contains(&c);
    if s.is_empty() || s.len() > MAX_SAFE || !s.bytes().all(plain) {
        return None;
    }
    let mixed = |run: &str| run.bytes().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    let token = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|run| run.len() >= 32 || (run.len() >= 16 && mixed(run)));
    (!token).then(|| s.to_string())
}

/// A JSON string through [`safe`], or null.
fn safe_value(v: &Value) -> Value {
    json!(v.as_str().and_then(safe))
}

/// The strings of a JSON array that pass [`safe`].
fn safe_strings<'a>(items: impl Iterator<Item = &'a Value>) -> Vec<String> {
    items.filter_map(Value::as_str).filter_map(safe).collect()
}

/// The check runs of a `GET .../commits/{sha}/check-runs` answer: the numeric id, the name,
/// status and conclusion through [`safe`], and whether GitHub Actions ran it (only then is the
/// id a job's id). The check's output and URLs are not taken.
pub fn checks(v: &Value) -> Vec<Value> {
    v["check_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            json!({
                "id": c["id"].as_u64(),
                "name": safe_value(&c["name"]),
                "status": safe_value(&c["status"]),
                "conclusion": safe_value(&c["conclusion"]),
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

/// The URL of a job's page, where a person reads its full log on GitHub under their own access,
/// built from the repository cake was given and the numeric run and job ids.
pub fn job_url(owner: &str, name: &str, run_id: u64, job_id: u64) -> String {
    format!("https://github.com/{owner}/{name}/actions/runs/{run_id}/job/{job_id}")
}

/// The names of a job's failed steps (`steps[].name` where the conclusion is `failure`, from a
/// `GET .../actions/jobs/{id}` answer) that pass [`safe`].
pub fn failed_steps(job: &Value) -> Vec<String> {
    let steps = job["steps"].as_array().into_iter().flatten();
    safe_strings(steps.filter(|s| s["conclusion"] == "failure").map(|s| &s["name"]))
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
/// ones that are idle, each through [`safe`].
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
    let idle = safe_strings(online.iter().filter(|r| r["busy"] == false).map(|r| &r["name"]));
    json!({"registered": matching.len(), "online": online.len(), "idle": idle})
}

/// What one pass read: each job read by its id (none when the read failed), and the runners
/// (not read: `None`; read and failed: `Some(None)`).
pub struct Read {
    pub jobs: Vec<(u64, Option<Value>)>,
    pub runners: Option<Option<Value>>,
}

/// The whole answer, built only from numbers, URLs built here, cake's own words and strings
/// that passed [`safe`].
pub fn answer(owner: &str, name: &str, head: &str, runs: &Value, read: &Read) -> Value {
    let mut out = checks(runs);
    for c in out.iter_mut() {
        let Some(id) = c["id"].as_u64() else { continue };
        let Some((_, job)) = read.jobs.iter().find(|(j, _)| *j == id) else { continue };
        let Some(job) = job else {
            c["job_error"] = json!(format!("GET /repos/{owner}/{name}/actions/jobs/{id} failed"));
            continue;
        };
        if let Some(run_id) = job["run_id"].as_u64() {
            c["url"] = json!(job_url(owner, name, run_id, id));
        }
        if failed(c) {
            c["failed_steps"] = json!(failed_steps(job));
            continue;
        }
        let labels = job["labels"].as_array().into_iter().flatten();
        let asks: Vec<String> =
            labels.clone().filter_map(Value::as_str).map(String::from).collect();
        c["labels"] = json!(safe_strings(labels));
        if let Some(runners) = &read.runners {
            c["runners"] = match runners {
                Some(r) => runners_for(&asks, r),
                None => {
                    json!({"error": format!("GET /repos/{owner}/{name}/actions/runners failed")})
                }
            };
        }
    }
    json!({
        "repo": format!("{owner}/{name}"),
        "head": head,
        "total_count": runs["total_count"].as_u64(),
        "checks": out,
        "note": NOTE,
    })
}

/// The strings of a JSON array.
fn strs(v: &Value) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// `cake gh checks ...`: the status to exit with.
pub fn main(args: &[String], now: u64, as_json: bool) -> Result<i32> {
    let flag = |name: &str| -> Option<String> {
        args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).last()
    };
    let repo = flag("--github-repo").unwrap_or_default();
    let (owner, name) = repo_parts(&repo)?;
    let head = head_sha(&flag("--head").unwrap_or_default())?;
    let who = match flag("--for").as_deref() {
        None | Some("background") => budget::Caller::Background,
        Some("key-run") => budget::Caller::KeyRun,
        Some(other) => bail!("--for takes `background` or `key-run`, not {other:?}"),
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
    let mut stopped = None;
    let stop = |left: &str| {
        format!(
            "stopped before {left}: it would send more than the {WORST_CASE} REST requests the \
             budget was cleared for; what was read is above"
        )
    };
    let client = cake_gh::client::Client::ambient(&url);
    spend.take();
    let path = format!("/repos/{owner}/{name}/commits/{head}/check-runs?per_page=100");
    let runs = crate::gh_get(&client, &path)
        .map_err(|_| anyhow!("cake gh checks: GET {path} failed; nothing more was read"))?;
    let mut read = Read { jobs: vec![], runners: None };
    let mut waiting = false;
    for c in checks(&runs).iter().filter(|c| c["actions"] == true && (failed(c) || queued(c))) {
        let Some(id) = c["id"].as_u64() else { continue };
        if read.jobs.len() == MAX_JOB_READS {
            break;
        }
        if !spend.take() {
            stopped = Some(stop("the rest of the jobs"));
            break;
        }
        let job = crate::gh_get(&client, &format!("/repos/{owner}/{name}/actions/jobs/{id}")).ok();
        waiting |= queued(c) && job.is_some();
        read.jobs.push((id, job));
    }
    if waiting && !spend.take() {
        stopped.get_or_insert_with(|| stop("the runners"));
    } else if waiting {
        let path = format!("/repos/{owner}/{name}/actions/runners?per_page=100");
        read.runners = Some(crate::gh_get(&client, &path).ok());
    }
    let mut a = answer(&owner, &name, &head, &runs, &read);
    if let Some(s) = &stopped {
        a["stopped"] = json!(s);
    }
    if as_json {
        println!("{a}");
        return Ok(0);
    }
    for c in a["checks"].as_array().into_iter().flatten() {
        let line = format!(
            "{}: {} {} {}",
            c["name"].as_str().unwrap_or("(name not shown)"),
            c["status"].as_str().unwrap_or("?"),
            c["conclusion"].as_str().unwrap_or("-"),
            c["url"].as_str().unwrap_or("")
        );
        println!("{}", line.trim_end());
        if let Some(e) = c["job_error"].as_str() {
            println!("  job not read: {e}");
        }
        let steps = strs(&c["failed_steps"]);
        if !steps.is_empty() {
            println!("  failed steps: {}", steps.join(", "));
        }
        if let Some(labels) = c["labels"].as_array() {
            let asks: Vec<&str> = labels.iter().filter_map(Value::as_str).collect();
            let r = &c["runners"];
            let runners = match r["error"].as_str() {
                Some(e) => format!("runners not read: {e}"),
                None => {
                    let idle = strs(&r["idle"]);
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
    println!("({NOTE})");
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
    fn each_check_run_gives_its_id_name_and_state_and_no_url_from_github() {
        let v = json!({"total_count": 2, "check_runs": [
            {"id": 11, "name": "test", "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"},
             "html_url": "https://github.com/o/r/actions/runs/5/job/11", "details_url": "https://example.invalid/d"},
            {"id": 12, "name": "codex", "status": "queued", "conclusion": null, "app": {"slug": "other"},
             "html_url": null, "details_url": "https://example.invalid/12"}]});
        let c = checks(&v);
        assert_eq!(c[0], json!({"id": 11, "name": "test", "status": "completed", "conclusion": "failure", "actions": true}));
        assert_eq!((c[1]["actions"].clone(), c[1]["url"].clone()), (json!(false), Value::Null));
        assert!(failed(&c[0]) && !queued(&c[0]) && queued(&c[1]));
    }

    #[test]
    fn the_filter_keeps_plain_names_and_drops_anything_else() {
        for kept in ["unit", "build (ubuntu-latest)", "Run cargo nextest run", "self-hosted", "a_b:c/d.e"] {
            assert_eq!(safe(kept).as_deref(), Some(kept));
        }
        // built at run time, so no whole token sits in the source
        let token = format!("gh{}_{}", "s", "Zx9".repeat(12));
        let asia = format!("AS{}{}", "IA", "QWERTY2345678901");
        let hex = "0123456789abcdef".repeat(2);
        for dropped in [
            "pw=hunter2".to_string(),
            "a\"b\"".to_string(),
            "it's".to_string(),
            "SECRET\tvalue".to_string(),
            "line\nbreak".to_string(),
            "https://u:p@example.com".to_string(),
            format!("deploy with {token}"),
            format!("key {asia}"),
            format!("sha {hex}"),
            String::new(),
            "x".repeat(MAX_SAFE + 1),
        ] {
            assert_eq!(safe(&dropped), None, "{dropped:?}");
        }
    }

    #[test]
    fn a_job_url_is_built_from_numeric_ids_and_the_given_repo_only() {
        assert_eq!(job_url("o", "r", 5, 11), "https://github.com/o/r/actions/runs/5/job/11");
        assert_eq!(repo_parts("o-1/r.x_y").unwrap(), ("o-1".to_string(), "r.x_y".to_string()));
        for bad in ["o/r x", "o/r?a=b", "o@x/r", "o/r/s", "/r"] {
            assert!(repo_parts(bad).is_err(), "{bad}");
        }
        let runs = json!({"check_runs": [
            {"id": 11, "name": "unit", "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}},
            {"id": 12, "name": "lint", "status": "completed", "conclusion": "failure", "app": {"slug": "github-actions"}}]});
        let job = |run_id: Value| json!({"run_id": run_id, "html_url": "https://example.invalid/x"});
        let read = Read { jobs: vec![(11, Some(job(json!(5)))), (12, Some(job(json!("5"))))], runners: None };
        let a = answer("o", "r", "h", &runs, &read);
        assert_eq!(a["checks"][0]["url"], "https://github.com/o/r/actions/runs/5/job/11");
        assert_eq!(a["checks"][1]["url"], Value::Null, "a run id that is not a number gives no URL");
    }

    #[test]
    fn a_failed_step_with_a_token_or_a_tab_is_dropped() {
        let token = format!("gh{}_{}", "s", "Zx9".repeat(12));
        let job = json!({"steps": [
            {"name": "Set up job", "conclusion": "success"},
            {"name": "Run cargo nextest run", "conclusion": "failure"},
            {"name": format!("deploy with {token}"), "conclusion": "failure"},
            {"name": "SECRET\tvalue", "conclusion": "failure"},
            {"name": "TOKEN=abc", "conclusion": "failure"},
            {"name": "x".repeat(MAX_SAFE + 1), "conclusion": "failure"}]});
        assert_eq!(failed_steps(&job), ["Run cargo nextest run"]);
        assert!(failed_steps(&json!({})).is_empty());
    }

    /// Every string in `v`, keys and values, at any depth.
    fn strings(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
            Value::Object(o) => o.iter().for_each(|(k, x)| {
                out.push(k.clone());
                strings(x, out);
            }),
            _ => {}
        }
    }

    #[test]
    fn no_secret_in_any_field_of_a_fixture_reaches_the_json_answer() {
        // built at run time, so no whole secret sits in the source
        let token = format!("gh{}_{}", "s", "Zx9".repeat(12));
        let asia = format!("AS{}{}", "IA", "QWERTY2345678901");
        let secrets = [
            token.clone(),
            asia.clone(),
            format!("{}{}", "hun", "ter2"),
            format!("{}{}", "open", "Sesame7"),
            format!("{}{}", "tab", "Secret99"),
            format!("{}{}", "s3cret", "pass"),
            "example.com".to_string(),
        ];
        let [_, _, hunter, sesame, tabbed, userinfo, _] = secrets.clone();
        let tainted = |plain: &str| format!("{plain} {token}");
        let runs = json!({"total_count": 3, "check_runs": [
            {"id": 11, "name": tainted("unit"), "status": "completed", "conclusion": "failure",
             "app": {"slug": "github-actions"},
             "html_url": format!("https://deploy:{userinfo}@example.com/{token}"),
             "details_url": format!("https://example.com/?pw={hunter}"),
             "output": {"title": format!("pw={hunter}"), "summary": format!("a\"b\" {sesame}"),
                        "text": format!("SECRET\t{tabbed} {asia}")}},
            {"id": 12, "name": "nix", "status": "queued", "conclusion": null, "app": {"slug": "github-actions"}},
            {"id": 13, "name": format!("x={hunter}"), "status": format!("q\"{sesame}\""),
             "conclusion": format!("SECRET\t{tabbed}"), "app": {"slug": asia.clone()}}]});
        let job = json!({"run_id": 5, "html_url": format!("https://example.com/{token}"),
            "labels": ["self-hosted", format!("pw={hunter}"), asia.clone()],
            "steps": [{"name": format!("deploy {token}"), "conclusion": "failure"},
                      {"name": format!("SECRET\t{tabbed}"), "conclusion": "failure"},
                      {"name": "Run tests", "conclusion": "failure"}]});
        let runners = json!({"runners": [
            {"name": format!("box-{asia}"), "status": "online", "busy": false,
             "labels": [{"name": "self-hosted"}, {"name": format!("pw={hunter}")}, {"name": asia.clone()}]},
            {"name": "box-1", "status": "online", "busy": false,
             "labels": [{"name": "self-hosted"}, {"name": format!("pw={hunter}")}, {"name": asia.clone()}]}]});
        let read = Read {
            jobs: vec![(11, Some(job.clone())), (12, Some(job))],
            runners: Some(Some(runners)),
        };
        let a = answer("o", "r", &"a".repeat(40), &runs, &read);
        let mut all = vec![];
        strings(&a, &mut all);
        for s in &all {
            for secret in &secrets {
                assert!(!s.contains(secret.as_str()), "{secret:?} in {s:?}: {a}");
            }
        }
        assert_eq!(a["checks"][0]["name"], Value::Null);
        assert_eq!(a["checks"][0]["url"], "https://github.com/o/r/actions/runs/5/job/11");
        assert_eq!(a["checks"][0]["failed_steps"], json!(["Run tests"]));
        assert_eq!(a["checks"][1]["labels"], json!(["self-hosted"]));
        assert_eq!(a["checks"][1]["runners"], json!({"registered": 2, "online": 2, "idle": ["box-1"]}));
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
