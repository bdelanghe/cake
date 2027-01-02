//! `cake ci`: every open pull request's CI as facts, and the frame that shows them by concern.
//!
//! **Facts.** For each open pull request in the shop snapshots (`<dir>/shop-<owner>.json`; for
//! empathic only the ones bdelanghe opened), the head commit's check runs and combined status, and
//! the base branch's required checks (the rulesets, else branch protection; a 403 or 404 means
//! none), read over REST through the client `cake shop` uses (gh, which a caller's
//! `GH_CONFIG_DIR` points at the cake hub's socket; cake never holds a token for this). Each check
//! run and status context is a `CiRun` fact, and a required context nothing reported is a
//! `CiExpected` fact. They are written to `<dir>/../ci/facts.jsonl`, one object a line, the whole
//! file at once (a temp file, then a rename). A pull request whose head is the one read last time
//! and whose checks had all finished is not read again: its facts are carried over. Other owners'
//! facts are kept as they were, so the file holds every owner however the runs are split.
//!
//! The vocabulary is CDEvents (`dev.cdevents.taskrun.queued|started|finished.0.2.0`) and the
//! OpenTelemetry CI/CD conventions (`cicd.pipeline.task.run.result`), with GitHub's own values kept
//! under `gh`. Each fact also says its concern, its band (`static`: the commit alone decides it;
//! `dynamic`: it needs execution or an environment) and `code_caused`: whether re-running the same
//! commit could change the result (`false`: it could, so the next step is to rerun).
//!
//! **Frame.** `ci.toml` maps check names to concerns. [`grid`] puts the facts in one row per
//! concern and one column per repo; a cell is the worst of its facts with a count, and its rows,
//! merge-blocking first. Classification reads the check's name and excerpt only: reading report
//! formats (SARIF, JUnit, OpenLineage) is a follow-up.
//!
//! **Rerun.** `cake ci rerun <owner/repo> <id> [--run] [--apply]`: a check run is asked again
//! (`POST /repos/{o}/{r}/check-runs/{id}/rerequest`), an Actions run (`--run`) reruns its failed
//! jobs (`POST /repos/{o}/{r}/actions/runs/{id}/rerun-failed-jobs`). A dry run unless `--apply`,
//! ending with the apply line; it sends nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

pub const QUEUED: &str = "dev.cdevents.taskrun.queued.0.2.0";
pub const STARTED: &str = "dev.cdevents.taskrun.started.0.2.0";
pub const FINISHED: &str = "dev.cdevents.taskrun.finished.0.2.0";

const EXPECTED_WHY: &str = "required but never reported (path filter or workflow not triggered)";
/// A check run queued longer than this has no runner: an infrastructure fault.
const STUCK_SECS: u64 = 600;
/// A fact's excerpt, in characters.
const EXCERPT_FACT: usize = 160;
/// A row's excerpt, in characters.
const EXCERPT_ROW: usize = 80;
/// Owners whose pull requests are read only when this login opened them.
const AUTHOR_ONLY: &[(&str, &str)] = &[("empathic", "bdelanghe")];

const USAGE: &str = "usage: cake ci [--dir D] [--owner O]... [--github gh] [--json]   read every open PR's CI into D/../ci/facts.jsonl (D: the shop snapshots, default ~/.local/state/cake-serve/ui)
       cake ci --facts [--dir D] --json                     the facts as they are, no GitHub read
       cake ci --concern [--dir D] [--json]                 the facts by concern and repo, no GitHub read
       cake ci rerun <owner/repo> <check_run_id|run_id> [--run] [--apply] [--github gh] [--json]   rerun a check run (an Actions run with --run); dry unless --apply";

/// One row of the frame, as `ci.toml` describes it.
#[derive(Deserialize, Debug)]
pub struct Concern {
    pub name: String,
    pub label: String,
    /// `static` or `dynamic`
    pub band: String,
    #[serde(default)]
    pub patterns: Vec<String>,
    /// names whose failure a rerun of the same commit could change (audits of unpinned deps)
    #[serde(default)]
    pub rerun_patterns: Vec<String>,
}

#[derive(Deserialize, Debug)]
pub struct Frame {
    pub rows: Vec<String>,
    pub fallback_fail: String,
    pub flaky: Vec<String>,
    pub concern: Vec<Concern>,
}

impl Frame {
    /// The concern named `name`; `ci.toml` names every row it lists.
    fn get(&self, name: &str) -> &Concern {
        self.concern
            .iter()
            .find(|c| c.name == name)
            .expect("ci.toml has a [[concern]] for every name it uses")
    }

    /// The first concern one of whose patterns is in `name`.
    fn matched(&self, name: &str) -> Option<&Concern> {
        let n = name.to_lowercase();
        self.concern.iter().find(|c| c.patterns.iter().any(|p| n.contains(p.as_str())))
    }

    fn is_flaky(&self, text: &str) -> bool {
        let t = text.to_lowercase();
        self.flaky.iter().any(|p| t.contains(p.as_str()))
    }
}

/// The frame, from `ci.toml`.
pub fn frame() -> &'static Frame {
    static F: OnceLock<Frame> = OnceLock::new();
    F.get_or_init(|| toml::from_str(include_str!("ci.toml")).expect("ci.toml parses"))
}

/// A check run's GitHub status and conclusion as a CDEvents type and an OTel result (`None` until
/// it has finished). An unknown conclusion is a failure.
pub fn check_run_event(status: &str, conclusion: Option<&str>) -> (&'static str, Option<&'static str>) {
    match status {
        "completed" => (
            FINISHED,
            Some(match conclusion.unwrap_or("") {
                "success" => "success",
                "neutral" | "skipped" => "skip",
                "timed_out" => "timeout",
                "cancelled" | "stale" => "cancellation",
                // failure, action_required, and whatever GitHub adds
                _ => "failure",
            }),
        ),
        "in_progress" => (STARTED, None),
        // queued, waiting, requested, pending
        _ => (QUEUED, None),
    }
}

/// A status context's state as a CDEvents type and an OTel result.
pub fn status_event(state: &str) -> (&'static str, Option<&'static str>) {
    match state {
        "success" => (FINISHED, Some("success")),
        "failure" => (FINISHED, Some("failure")),
        "error" => (FINISHED, Some("error")),
        // pending
        _ => (STARTED, None),
    }
}

/// Whether an OTel result passes: the process said 0, mapped (success, or skipped and neutral).
pub fn passing(result: Option<&str>) -> bool {
    matches!(result, Some("success" | "skip"))
}

/// The next step for a fact that is not passing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Fix,
    Rerun,
    Act,
    Unblock,
}

impl Verb {
    pub fn word(self) -> &'static str {
        match self {
            Verb::Fix => "fix",
            Verb::Rerun => "rerun",
            Verb::Act => "act",
            Verb::Unblock => "unblock",
        }
    }
}

/// What GitHub said of one check, for [`classify`].
#[derive(Debug, Clone, Copy)]
pub enum Raw<'a> {
    /// `stuck`: queued past [`STUCK_SECS`] with no runner
    CheckRun { status: &'a str, conclusion: Option<&'a str>, stuck: bool },
    Status { state: &'a str },
    /// required, and nothing reported
    Expected,
}

/// Where a fact goes in the frame and what is next for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    pub concern: String,
    pub band: String,
    /// for a failure: whether it is the code's (a rerun of the same commit could not change it);
    /// `None` for what passes, is still going, or never reported
    pub code_caused: Option<bool>,
    pub action: Option<Verb>,
}

fn class(c: &Concern, code_caused: Option<bool>, action: Option<Verb>) -> Class {
    Class { concern: c.name.clone(), band: c.band.clone(), code_caused, action }
}

/// A plain failure in concern `c`: static is the code's; infrastructure and unpinned audits are
/// not; a dynamic one is the code's unless its name or excerpt says flaky or infra.
fn failed(f: &Frame, c: &Concern, name: &str, excerpt: &str) -> Class {
    let lname = name.to_lowercase();
    let code = if c.name == "infrastructure" || c.rerun_patterns.iter().any(|p| lname.contains(p.as_str())) {
        false
    } else if c.band == "static" {
        true
    } else {
        !(f.is_flaky(name) || f.is_flaky(excerpt))
    };
    class(c, Some(code), Some(if code { Verb::Fix } else { Verb::Rerun }))
}

/// The concern, band, `code_caused` and next step of one check. The test of `code_caused`: could
/// re-running the same commit change the result?
pub fn classify(name: &str, excerpt: &str, raw: Raw<'_>) -> Class {
    let f = frame();
    let matched = f.matched(name);
    let other = f.get("other");
    let fallback = || matched.unwrap_or_else(|| f.get(&f.fallback_fail));
    match raw {
        Raw::Expected => class(matched.unwrap_or(other), None, Some(Verb::Unblock)),
        Raw::CheckRun { status, conclusion, stuck } => match check_run_event(status, conclusion).1 {
            None if stuck => class(f.get("infrastructure"), Some(false), Some(Verb::Rerun)),
            None => class(matched.unwrap_or(other), None, None),
            Some(r) if passing(Some(r)) => class(matched.unwrap_or(other), None, None),
            Some(_) => match conclusion.unwrap_or("") {
                "action_required" => class(fallback(), Some(false), Some(Verb::Act)),
                "timed_out" | "cancelled" | "stale" => class(fallback(), Some(false), Some(Verb::Rerun)),
                _ => failed(f, fallback(), name, excerpt),
            },
        },
        Raw::Status { state } => match state {
            "failure" => failed(f, fallback(), name, excerpt),
            "error" => class(fallback(), Some(false), Some(Verb::Rerun)),
            _ => class(matched.unwrap_or(other), None, None),
        },
    }
}

/// Unix seconds of an ISO 8601 UTC time (`2026-12-13T16:57:59Z`).
pub fn unix(iso: &str) -> Option<u64> {
    let n = |r: std::ops::Range<usize>| iso.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // days from the civil date (H. Hinnant)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + s).ok()
}

/// `ts` as ISO 8601 UTC to the second.
pub fn iso(ts: u64) -> String {
    format!("{}T{:02}:{:02}:{:02}Z", cake_gh::shop::iso_day(ts), ts % 86_400 / 3600, ts % 3600 / 60, ts % 60)
}

/// At most `max` characters of `s`, with an ellipsis when cut.
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut o: String = s.chars().take(max.saturating_sub(1)).collect();
    o.push('…');
    o
}

/// The first line of `s` that has words, clipped to `max`.
fn first_line(s: &str, max: usize) -> String {
    clip(s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""), max)
}

/// The Actions run id in a check run's `details_url` (`…/actions/runs/<id>/job/<job>`).
pub fn actions_run_id(details_url: &str) -> Option<u64> {
    let (_, rest) = details_url.split_once("/actions/runs/")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The pull request a fact is about.
#[derive(Debug, Clone)]
pub struct PrAt {
    pub repo: String,
    pub pr: u64,
    pub sha: String,
    pub base: String,
    pub pr_url: String,
}

fn result_value(r: Option<&str>) -> Value {
    r.map_or(Value::Null, |r| json!(r))
}

fn class_fields(fact: &mut Value, c: &Class) {
    fact["concern"] = json!(c.concern);
    fact["band"] = json!(c.band);
    fact["code_caused"] = c.code_caused.map_or(Value::Null, |b| json!(b));
    fact["action"] = c.action.map_or(Value::Null, |v| json!(v.word()));
}

/// The `CiRun` fact of one check run.
pub fn check_run_fact(p: &PrAt, cr: &Value, required: &[String], now: u64) -> Value {
    let name = cr["name"].as_str().unwrap_or("");
    let status = cr["status"].as_str().unwrap_or("");
    let conclusion = cr["conclusion"].as_str();
    let (cd, result) = check_run_event(status, conclusion);
    let o = &cr["output"];
    let text = o["title"].as_str().filter(|t| !t.trim().is_empty()).or(o["summary"].as_str()).unwrap_or("");
    let excerpt = first_line(text, EXCERPT_FACT);
    let started = cr["started_at"].as_str();
    let stuck = cd == QUEUED && started.and_then(unix).is_some_and(|t| now.saturating_sub(t) > STUCK_SECS);
    let c = classify(name, &excerpt, Raw::CheckRun { status, conclusion, stuck });
    let details = cr["details_url"].as_str().unwrap_or("");
    let url = cr["html_url"].as_str().filter(|u| !u.is_empty()).unwrap_or(details);
    let mut fact = json!({
        "kind": "CiRun",
        "id": format!("gh:{}@{}:github.check_run:{name}", p.repo, p.sha),
        "repo": p.repo, "pr": p.pr, "sha": p.sha, "base": p.base, "pr_url": p.pr_url,
        "source": "github.check_run",
        "name": name,
        "app": cr["app"]["slug"],
        "cdevents": cd,
        "otel": {
            "cicd.pipeline.task.run.result": result_value(result),
            "cicd.pipeline.task.name": name,
            "cicd.pipeline.task.run.url.full": url,
        },
        "gh": {"status": status, "conclusion": conclusion},
        "required": required.iter().any(|r| r == name),
        "excerpt": excerpt,
        "url": url,
        "started_at": cr["started_at"],
        "completed_at": cr["completed_at"],
        "observed_at": iso(now),
        "check_run_id": cr["id"],
        "run_id": actions_run_id(details).map_or(Value::Null, |r| json!(r)),
    });
    class_fields(&mut fact, &c);
    fact
}

/// The `CiRun` fact of one status context.
pub fn status_fact(p: &PrAt, st: &Value, required: &[String], now: u64) -> Value {
    let name = st["context"].as_str().unwrap_or("");
    let state = st["state"].as_str().unwrap_or("pending");
    let (cd, result) = status_event(state);
    let excerpt = first_line(st["description"].as_str().unwrap_or(""), EXCERPT_FACT);
    let c = classify(name, &excerpt, Raw::Status { state });
    let url = st["target_url"].as_str().unwrap_or("");
    let mut fact = json!({
        "kind": "CiRun",
        "id": format!("gh:{}@{}:github.status:{name}", p.repo, p.sha),
        "repo": p.repo, "pr": p.pr, "sha": p.sha, "base": p.base, "pr_url": p.pr_url,
        "source": "github.status",
        "name": name,
        "app": st["creator"]["login"],
        "cdevents": cd,
        "otel": {
            "cicd.pipeline.task.run.result": result_value(result),
            "cicd.pipeline.task.name": name,
            "cicd.pipeline.task.run.url.full": url,
        },
        "gh": {"state": state},
        "required": required.iter().any(|r| r == name),
        "excerpt": excerpt,
        "url": url,
        "started_at": st["created_at"],
        "completed_at": if cd == FINISHED { st["updated_at"].clone() } else { Value::Null },
        "observed_at": iso(now),
    });
    class_fields(&mut fact, &c);
    fact
}

/// The `CiExpected` fact of a required context nothing reported.
pub fn expected_fact(p: &PrAt, context: &str, now: u64) -> Value {
    let c = classify(context, "", Raw::Expected);
    let mut fact = json!({
        "kind": "CiExpected",
        "id": format!("gh:{}@{}:expected:{context}", p.repo, p.sha),
        "repo": p.repo, "pr": p.pr, "sha": p.sha, "base": p.base, "pr_url": p.pr_url,
        "name": context,
        "required": true,
        "cdevents": null,
        "why": EXPECTED_WHY,
        "observed_at": iso(now),
    });
    class_fields(&mut fact, &c);
    fact
}

/// The latest run of each check name: a rerun has a higher id, and is what counts.
pub fn latest_runs(runs: &[Value]) -> Vec<Value> {
    let mut by: BTreeMap<String, Value> = BTreeMap::new();
    for r in runs {
        let name = r["name"].as_str().unwrap_or("").to_string();
        let id = r["id"].as_u64().unwrap_or(0);
        if by.get(&name).is_none_or(|o| o["id"].as_u64().unwrap_or(0) < id) {
            by.insert(name, r.clone());
        }
    }
    by.into_values().collect()
}

/// Every fact of one pull request's head: its check runs (the latest of each name), its status
/// contexts, and a `CiExpected` for each required context neither reported.
pub fn pr_facts(p: &PrAt, runs: &[Value], statuses: &[Value], required: &[String], now: u64) -> Vec<Value> {
    let runs = latest_runs(runs);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut facts = Vec::new();
    for cr in &runs {
        seen.insert(cr["name"].as_str().unwrap_or("").to_string());
        facts.push(check_run_fact(p, cr, required, now));
    }
    for st in statuses {
        seen.insert(st["context"].as_str().unwrap_or("").to_string());
        facts.push(status_fact(p, st, required, now));
    }
    for r in required {
        if !seen.contains(r) {
            facts.push(expected_fact(p, r, now));
        }
    }
    facts
}

/// The combined status of some status contexts' states: failure if any failed or errored;
/// pending if any is pending, or there are none; else success.
pub fn combined_status(states: &[&str]) -> &'static str {
    if states.iter().any(|s| matches!(*s, "failure" | "error")) {
        "failure"
    } else if states.is_empty() || states.contains(&"pending") {
        "pending"
    } else {
        "success"
    }
}

fn fact_result(f: &Value) -> Option<&str> {
    f["otel"]["cicd.pipeline.task.run.result"].as_str()
}

/// Whether one pull request's facts block its merge: a required fact that is not passing, or a
/// `CiExpected`.
pub fn merge_blocked(facts: &[&Value]) -> bool {
    facts
        .iter()
        .any(|f| f["kind"] == "CiExpected" || (f["required"] == true && !passing(fact_result(f))))
}

/// Where a fact stands in the grid: its next step (`fix`, `unblock`, `act`, `rerun`), else
/// `pending` while it goes, else `pass`.
pub fn state(f: &Value) -> &'static str {
    match f["action"].as_str() {
        Some("fix") => "fix",
        Some("unblock") => "unblock",
        Some("act") => "act",
        Some("rerun") => "rerun",
        _ if f["cdevents"] == FINISHED => "pass",
        _ => "pending",
    }
}

/// How bad a state is: the worst of a cell is the highest.
pub fn rank(state: &str) -> u8 {
    match state {
        "fix" => 5,
        "unblock" => 4,
        "act" => 3,
        "rerun" => 2,
        "pending" => 1,
        _ => 0,
    }
}

/// Whether a fact blocks its pull request's merge.
pub fn blocks(f: &Value) -> bool {
    f["kind"] == "CiExpected" || (f["required"] == true && state(f) != "pass")
}

/// The id and kind (`actions_run`, `check_run`) a rerun of this fact sends; `None` for a status
/// context, which GitHub cannot be asked to rerun.
pub fn rerun_target(f: &Value) -> Option<(u64, &'static str)> {
    if let Some(r) = f["run_id"].as_u64() {
        return Some((r, "actions_run"));
    }
    f["check_run_id"].as_u64().map(|c| (c, "check_run"))
}

/// One row of a cell: `repo#N · check · excerpt · link · next action`.
pub fn row(f: &Value) -> Value {
    let st = state(f);
    let action = match st {
        "rerun" => match rerun_target(f) {
            Some((id, kind)) => json!({
                "verb": "To rerun", "method": "POST", "path": "/api/ci/rerun",
                "body": {"repo": f["repo"], "run_id": id, "kind": kind},
            }),
            None => json!({"verb": "To rerun", "href": f["url"]}),
        },
        "fix" => json!({"verb": "To fix", "href": f["pr_url"], "row": f["id"]}),
        "unblock" => json!({"verb": "To unblock", "href": f["pr_url"], "row": f["id"]}),
        "act" => json!({"verb": "To act", "href": f["url"]}),
        _ => Value::Null,
    };
    let excerpt = f["excerpt"].as_str().or(f["why"].as_str()).unwrap_or("");
    json!({
        "id": f["id"], "repo": f["repo"], "pr": f["pr"], "pr_url": f["pr_url"],
        "check": f["name"], "excerpt": clip(excerpt, EXCERPT_ROW), "url": f["url"],
        "required": f["required"], "blocks_merge": blocks(f), "state": st,
        "code_caused": f["code_caused"], "action": action,
    })
}

/// One cell: the worst state of its facts, how many are at it, and every fact that does not pass
/// as a row: merge-blocking first, then worst first, then by pull request and check.
pub fn cell(here: &[&Value]) -> Value {
    let worst = here.iter().map(|f| state(f)).max_by_key(|s| rank(s)).unwrap_or("pass");
    let count = here.iter().filter(|f| state(f) == worst).count();
    let mut rows: Vec<&Value> = here.iter().copied().filter(|f| state(f) != "pass").collect();
    rows.sort_by(|a, b| {
        blocks(b)
            .cmp(&blocks(a))
            .then(rank(state(b)).cmp(&rank(state(a))))
            .then(a["pr"].as_u64().cmp(&b["pr"].as_u64()))
            .then(a["name"].as_str().cmp(&b["name"].as_str()))
    });
    json!({"worst": worst, "count": count, "rows": rows.iter().map(|f| row(f)).collect::<Vec<_>>()})
}

/// Each pull request's rollup: its combined status (its status contexts) and whether it is
/// merge-blocked.
pub fn prs(facts: &[Value]) -> Vec<Value> {
    let mut by: BTreeMap<(String, u64), Vec<&Value>> = BTreeMap::new();
    for f in facts {
        let key = (f["repo"].as_str().unwrap_or("").to_string(), f["pr"].as_u64().unwrap_or(0));
        by.entry(key).or_default().push(f);
    }
    by.into_iter()
        .map(|((repo, pr), fs)| {
            let states: Vec<&str> = fs
                .iter()
                .filter(|f| f["source"] == "github.status")
                .filter_map(|f| f["gh"]["state"].as_str())
                .collect();
            json!({
                "repo": repo, "pr": pr, "pr_url": fs[0]["pr_url"], "sha": fs[0]["sha"],
                "combined_status": combined_status(&states),
                "merge_blocked": merge_blocked(&fs),
            })
        })
        .collect()
}

/// The frame over `facts`: `{bands:[{band, concerns:[{concern, label, cells:{repo:{worst, count,
/// rows}}}]}], repos, prs}`. Every concern row of `ci.toml` is there (`other` only when it holds
/// something); a cell only where the repo has facts of that concern.
pub fn grid(facts: &[Value]) -> Value {
    let f = frame();
    let repos: Vec<String> = facts
        .iter()
        .filter_map(|x| x["repo"].as_str().map(str::to_string))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut bands = Vec::new();
    for band in ["static", "dynamic"] {
        let mut concerns = Vec::new();
        for name in &f.rows {
            let c = f.get(name);
            if c.band != band {
                continue;
            }
            let mine: Vec<&Value> = facts.iter().filter(|x| x["concern"] == c.name.as_str()).collect();
            if c.name == "other" && mine.is_empty() {
                continue;
            }
            let mut cells = serde_json::Map::new();
            for repo in &repos {
                let here: Vec<&Value> = mine.iter().copied().filter(|x| x["repo"] == repo.as_str()).collect();
                if !here.is_empty() {
                    cells.insert(repo.clone(), cell(&here));
                }
            }
            concerns.push(json!({"concern": c.name, "label": c.label, "cells": cells}));
        }
        bands.push(json!({"band": band, "concerns": concerns}));
    }
    json!({"bands": bands, "repos": repos, "prs": prs(facts)})
}

/// The grid as lines: one per concern, each repo's worst and count.
pub fn render(g: &Value) -> String {
    let mut s = String::new();
    for b in g["bands"].as_array().into_iter().flatten() {
        s += &format!("{}:\n", b["band"].as_str().unwrap_or(""));
        for c in b["concerns"].as_array().into_iter().flatten() {
            let cells: Vec<String> = c["cells"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(repo, v)| format!("{repo} {} {}", v["worst"].as_str().unwrap_or(""), v["count"]))
                .collect();
            s += &format!(
                "  {}: {}\n",
                c["label"].as_str().unwrap_or(""),
                if cells.is_empty() { "nothing".to_string() } else { cells.join(", ") }
            );
        }
    }
    s
}

/// Whether `r` is an `owner/name` of GitHub's characters only: safe in a path and an argument.
pub fn valid_repo(r: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty() && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    r.split_once('/').is_some_and(|(o, n)| part(o) && part(n))
}

/// The request a rerun sends: a check run's rerequest, or an Actions run's failed jobs (`run`).
pub fn rerun_request(repo: &str, id: u64, run: bool) -> Result<cake_gh::Request> {
    if !valid_repo(repo) {
        bail!("{repo:?} is not owner/name; nothing was sent");
    }
    let path = if run {
        format!("/repos/{repo}/actions/runs/{id}/rerun-failed-jobs")
    } else {
        format!("/repos/{repo}/check-runs/{id}/rerequest")
    };
    Ok(cake_gh::Request { method: "POST".into(), path, body: Value::Null, slice: None })
}

/// A rerun: dry (nothing sent; what would be, and the apply line) unless `apply`, when the one
/// request goes through `send` as a write.
pub fn rerun(
    send: &mut dyn FnMut(&cake_gh::Request) -> Result<(u16, Value)>,
    repo: &str,
    id: u64,
    run: bool,
    apply: bool,
) -> Result<Value> {
    let req = rerun_request(repo, id, run)?;
    let what = format!("{} {}", req.method, req.path);
    if !apply {
        return Ok(json!({
            "apply": false,
            "would": what,
            "apply_line": format!("cake ci rerun {repo} {id}{} --apply", if run { " --run" } else { "" }),
        }));
    }
    let (st, v) = send(&req)?;
    if !(200..300).contains(&st) {
        bail!("{what} -> {st}: {}", v["message"].as_str().unwrap_or("GitHub did not say why"));
    }
    Ok(json!({"apply": true, "sent": what, "status": st}))
}

fn get_request(path: &str) -> cake_gh::Request {
    cake_gh::Request { method: "GET".into(), path: path.into(), body: Value::Null, slice: None }
}

/// One GET: the body of a 2xx, else an error.
fn get(send: &mut dyn FnMut(&cake_gh::Request) -> Result<(u16, Value)>, path: &str) -> Result<Value> {
    let (st, v) = send(&get_request(path))?;
    if st >= 300 {
        bail!("GET {path} -> {st}");
    }
    Ok(v)
}

/// The contexts branch protection's `required_status_checks` names (`contexts`, and `checks`).
pub fn protection_contexts(v: &Value) -> Vec<String> {
    let mut names: Vec<String> = v["contexts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_string))
        .chain(v["checks"].as_array().into_iter().flatten().filter_map(|c| c["context"].as_str().map(str::to_string)))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The checks `base` requires: its rulesets' `required_status_checks`, else branch protection's;
/// a 403 or 404 from protection means none.
fn required_checks(
    send: &mut dyn FnMut(&cake_gh::Request) -> Result<(u16, Value)>,
    repo: &str,
    base: &str,
) -> Result<Vec<String>> {
    let b = cake_gh::read::enc(base);
    let rules = cake_gh::read::get_all(
        &mut |q: &str| get(&mut *send, q),
        &format!("/repos/{repo}/rules/branches/{b}"),
        None,
    );
    if let Ok(r) = rules {
        let names = cake_gh::read::required_checks(&Value::Array(r));
        if !names.is_empty() {
            return Ok(names);
        }
    }
    let path = format!("/repos/{repo}/branches/{b}/protection/required_status_checks");
    let (st, v) = send(&get_request(&path))?;
    match st {
        200..=299 => Ok(protection_contexts(&v)),
        403 | 404 => Ok(vec![]),
        _ => bail!("GET {path} -> {st}"),
    }
}

/// The open pull requests a shop snapshot lists for `owner`: `(owner/name, number)`.
pub fn open_prs(owner: &str, snapshot: &Value) -> Vec<(String, u64)> {
    let mut v = Vec::new();
    for key in ["repos", "no_wip"] {
        for r in snapshot[key].as_array().into_iter().flatten() {
            let Some(name) = r["repo"].as_str() else { continue };
            let full = if name.contains('/') { name.to_string() } else { format!("{owner}/{name}") };
            for p in r["pulls"].as_array().into_iter().flatten() {
                if let Some(n) = p["number"].as_u64() {
                    v.push((full.clone(), n));
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Whether facts read before still hold for head `sha`: they are of it, and every check had
/// finished. A `CiExpected` may still report, so it is read again.
pub fn unchanged(before: &[&Value], sha: &str) -> bool {
    !before.is_empty() && before.iter().all(|f| f["sha"] == sha && f["kind"] == "CiRun" && f["cdevents"] == FINISHED)
}

fn of_owner(f: &Value, owner: &str) -> bool {
    f["repo"].as_str().and_then(|r| r.split_once('/')).is_some_and(|(o, _)| o == owner)
}

/// One pull request's facts: `None` when it is no longer open or not one to read; the bool says
/// whether GitHub was read for them (`false`: carried over).
fn read_pr(
    send: &mut dyn FnMut(&cake_gh::Request) -> Result<(u16, Value)>,
    owner: &str,
    repo: &str,
    n: u64,
    before: &[&Value],
    required: &mut HashMap<(String, String), Vec<String>>,
    now: u64,
) -> Result<Option<(Vec<Value>, bool)>> {
    let pr = get(&mut *send, &format!("/repos/{repo}/pulls/{n}"))?;
    if pr["state"] != "open" {
        return Ok(None);
    }
    let login = pr["user"]["login"].as_str().unwrap_or("");
    if AUTHOR_ONLY.iter().any(|(o, a)| *o == owner && !login.eq_ignore_ascii_case(a)) {
        return Ok(None);
    }
    let sha = pr["head"]["sha"].as_str().unwrap_or("").to_string();
    if sha.is_empty() {
        bail!("GitHub names no head commit");
    }
    if unchanged(before, &sha) {
        return Ok(Some((before.iter().map(|f| (*f).clone()).collect(), false)));
    }
    let base = pr["base"]["ref"].as_str().unwrap_or("main").to_string();
    let at = PrAt {
        repo: repo.to_string(),
        pr: n,
        sha: sha.clone(),
        base: base.clone(),
        pr_url: pr["html_url"].as_str().unwrap_or("").to_string(),
    };
    let key = (repo.to_string(), base.clone());
    if !required.contains_key(&key) {
        let r = required_checks(&mut *send, repo, &base)?;
        required.insert(key.clone(), r);
    }
    let runs = cake_gh::land::check_runs(
        &mut |q: &str| get(&mut *send, q),
        &format!("/repos/{repo}/commits/{sha}/check-runs"),
    )?;
    let status = get(&mut *send, &format!("/repos/{repo}/commits/{sha}/status?per_page=100"))?;
    let runs = runs["check_runs"].as_array().cloned().unwrap_or_default();
    let statuses = status["statuses"].as_array().cloned().unwrap_or_default();
    Ok(Some((pr_facts(&at, &runs, &statuses, &required[&key], now), true)))
}

/// What one owner's read did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// every fact: the other owners' as they were, then this owner's
    pub facts: Vec<Value>,
    /// pull requests read from GitHub
    pub read: usize,
    /// pull requests carried over (same head, every check finished)
    pub kept: usize,
    /// pull requests that could not be read, with why; their facts from before are kept
    pub failed: Vec<String>,
}

/// Read `owner`'s open pull requests (from its shop `snapshot`) into facts, over `prior`.
pub fn ingest_owner(
    send: &mut dyn FnMut(&cake_gh::Request) -> Result<(u16, Value)>,
    owner: &str,
    snapshot: &Value,
    prior: &[Value],
    now: u64,
) -> Outcome {
    let mut out = Outcome {
        facts: prior.iter().filter(|f| !of_owner(f, owner)).cloned().collect(),
        ..Outcome::default()
    };
    let mut required: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (repo, n) in open_prs(owner, snapshot) {
        let before: Vec<&Value> =
            prior.iter().filter(|f| f["repo"] == repo.as_str() && f["pr"].as_u64() == Some(n)).collect();
        match read_pr(&mut *send, owner, &repo, n, &before, &mut required, now) {
            Ok(Some((facts, fresh))) => {
                if fresh {
                    out.read += 1;
                } else {
                    out.kept += 1;
                }
                out.facts.extend(facts);
            }
            Ok(None) => {}
            Err(e) => {
                out.failed.push(format!("{repo}#{n}: {e:#}"));
                out.facts.extend(before.into_iter().cloned());
            }
        }
    }
    out
}

/// Where the facts live for shop snapshots in `snapshot_dir`: `<snapshot_dir>/../ci/facts.jsonl`
/// (`~/.local/state/cake-serve/ci/facts.jsonl` beside `…/cake-serve/ui`).
pub fn facts_path(snapshot_dir: &Path) -> PathBuf {
    snapshot_dir.parent().unwrap_or(snapshot_dir).join("ci").join("facts.jsonl")
}

/// The facts in `path`; none when it is missing. A line that is not JSON is skipped.
pub fn read_facts(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .map(|t| t.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect())
        .unwrap_or_default()
}

/// Write `facts` to `path`, one a line, all at once: a temp file beside it, then a rename.
pub fn write_facts(path: &Path, facts: &[Value]) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut text = String::new();
    for f in facts {
        text.push_str(&f.to_string());
        text.push('\n');
    }
    let tmp = path.with_extension(format!("jsonl.tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// The snapshot folder when `out_path` (a `cake shop --out`) is a snapshot the host loop keeps,
/// in [`crate::shop_refresh::state_dir`]; the CI read is chained only after those, so a test or a
/// one-off `--out` elsewhere reads nothing more.
pub fn chained_dir(out_path: &str) -> Option<PathBuf> {
    let state = crate::shop_refresh::state_dir()?;
    let parent = Path::new(out_path).parent()?;
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    let a = std::fs::canonicalize(parent).ok()?;
    let b = std::fs::canonicalize(&state).ok()?;
    (a == b).then_some(a)
}

/// The line an owner's read ends with.
fn outcome_line(owner: &str, o: &Outcome) -> String {
    format!(
        "cake ci: {owner}: {} pull request(s) read, {} unchanged{}",
        o.read,
        o.kept,
        if o.failed.is_empty() { String::new() } else { format!(", {} not read (kept as they were)", o.failed.len()) }
    )
}

/// After `cake shop --out` wrote `owner`'s snapshot into `snapshot_dir`: read its pull requests'
/// CI and rewrite the facts file. The line to log.
pub fn after_shop(
    send: &mut dyn FnMut(&cake_gh::Request) -> Result<(u16, Value)>,
    snapshot_dir: &Path,
    owner: &str,
    snapshot: &Value,
    now: u64,
) -> Result<String> {
    let path = facts_path(snapshot_dir);
    let o = ingest_owner(send, owner, snapshot, &read_facts(&path), now);
    for e in &o.failed {
        eprintln!("cake ci: {e}");
    }
    write_facts(&path, &o.facts)?;
    Ok(outcome_line(owner, &o))
}

/// `cake ci ...`: the status to exit with.
pub fn main(args: &[String], now: u64, as_json: bool) -> Result<i32> {
    let has = |f: &str| args.iter().any(|a| a == f);
    crate::valued(args, "--github")?;
    let url = crate::arg(args, "--github", "gh");
    if args.get(1).map(String::as_str) == Some("rerun") {
        let (Some(repo), Some(id)) = (args.get(2), args.get(3)) else {
            bail!("{USAGE}");
        };
        let id: u64 = id.parse().map_err(|_| anyhow!("the id to rerun is a number, got {id:?}; nothing was sent"))?;
        let client = cake_gh::client::Client::ambient(&url);
        let v = rerun(&mut |r: &cake_gh::Request| client.send(r), repo, id, has("--run"), has("--apply"))?;
        if as_json {
            crate::out(&format!("{v}\n"));
        } else if v["apply"] == true {
            crate::out(&format!("sent {}: {}\n", v["sent"].as_str().unwrap_or(""), v["status"]));
        } else {
            crate::out(&format!(
                "would send {}; nothing was sent\n{}\n",
                v["would"].as_str().unwrap_or(""),
                v["apply_line"].as_str().unwrap_or("")
            ));
        }
        return Ok(0);
    }
    if let Some(other) = args.get(1).filter(|a| !a.starts_with("--")) {
        bail!("there is no `cake ci {other}`\n{USAGE}");
    }
    crate::valued(args, "--dir")?;
    crate::valued(args, "--owner")?;
    let dir = match crate::arg(args, "--dir", "").as_str() {
        "" => crate::shop_refresh::state_dir()
            .ok_or_else(|| anyhow!("no --dir given, and neither XDG_STATE_HOME nor HOME is set"))?,
        d => PathBuf::from(d),
    };
    let path = facts_path(&dir);
    if has("--concern") {
        let g = grid(&read_facts(&path));
        crate::out(&if as_json { format!("{g}\n") } else { render(&g) });
        return Ok(0);
    }
    if has("--facts") {
        let facts = read_facts(&path);
        crate::out(&format!("{}\n", Value::Array(facts)));
        return Ok(0);
    }
    let mut owners: Vec<String> = args.windows(2).filter(|w| w[0] == "--owner").map(|w| w[1].clone()).collect();
    if owners.is_empty() {
        owners = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().to_str().and_then(crate::shop_refresh::snapshot_owner))
                    .collect()
            })
            .unwrap_or_default();
        owners.sort();
    }
    let client = cake_gh::client::Client::ambient(&url);
    let mut facts = read_facts(&path);
    let mut lines = Vec::new();
    let mut failed = 0;
    for owner in &owners {
        let snap = dir.join(format!("shop-{owner}.json"));
        let Some(snapshot) = std::fs::read_to_string(&snap).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            lines.push(format!("cake ci: {owner}: no shop snapshot at {}; skipped", snap.display()));
            continue;
        };
        let o = ingest_owner(&mut |r: &cake_gh::Request| client.send(r), owner, &snapshot, &facts, now);
        for e in &o.failed {
            eprintln!("cake ci: {e}");
        }
        failed += o.failed.len();
        lines.push(outcome_line(owner, &o));
        facts = o.facts;
    }
    write_facts(&path, &facts)?;
    if as_json {
        crate::out(&format!("{}\n", Value::Array(facts)));
    } else {
        for l in &lines {
            crate::out(&format!("{l}\n"));
        }
        crate::out(&format!("wrote {}\n", path.display()));
    }
    Ok(if failed > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_001_911;

    fn at() -> PrAt {
        PrAt {
            repo: "o/r".into(),
            pr: 7,
            sha: "abc".into(),
            base: "main".into(),
            pr_url: "https://github.com/o/r/pull/7".into(),
        }
    }

    fn run(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> Value {
        json!({"id": id, "name": name, "status": status, "conclusion": conclusion,
               "app": {"slug": "github-actions"},
               "html_url": format!("https://github.com/o/r/runs/{id}"),
               "details_url": format!("https://github.com/o/r/actions/runs/9{id}/job/{id}"),
               "started_at": iso(NOW - 60), "completed_at": null,
               "output": {"title": null, "summary": "error: very complex type used\nmore"}})
    }

    fn status(context: &str, state: &str, description: &str) -> Value {
        json!({"context": context, "state": state, "description": description,
               "target_url": "https://ci.example/1", "creator": {"login": "bot"},
               "created_at": iso(NOW - 60), "updated_at": iso(NOW)})
    }

    #[test]
    fn every_check_run_conclusion_maps_to_cdevents_and_an_otel_result() {
        for (status, conclusion, cd, result) in [
            ("queued", None, QUEUED, None),
            ("waiting", None, QUEUED, None),
            ("in_progress", None, STARTED, None),
            ("completed", Some("success"), FINISHED, Some("success")),
            ("completed", Some("neutral"), FINISHED, Some("skip")),
            ("completed", Some("skipped"), FINISHED, Some("skip")),
            ("completed", Some("failure"), FINISHED, Some("failure")),
            ("completed", Some("timed_out"), FINISHED, Some("timeout")),
            ("completed", Some("cancelled"), FINISHED, Some("cancellation")),
            ("completed", Some("action_required"), FINISHED, Some("failure")),
            ("completed", Some("stale"), FINISHED, Some("cancellation")),
        ] {
            assert_eq!(check_run_event(status, conclusion), (cd, result), "{status} {conclusion:?}");
        }
        for pass in ["success", "neutral", "skipped"] {
            assert!(passing(check_run_event("completed", Some(pass)).1), "{pass}");
        }
        for fail in ["failure", "timed_out", "cancelled", "action_required", "stale"] {
            assert!(!passing(check_run_event("completed", Some(fail)).1), "{fail}");
        }
        // the raw values are kept under `gh`
        let f = check_run_fact(&at(), &run(1, "check / clippy", "completed", Some("stale")), &[], NOW);
        assert_eq!(f["gh"], json!({"status": "completed", "conclusion": "stale"}));
        assert_eq!(f["otel"]["cicd.pipeline.task.run.result"], "cancellation");
        assert_eq!(f["id"], "gh:o/r@abc:github.check_run:check / clippy");
        assert_eq!(f["excerpt"], "error: very complex type used");
        assert_eq!(f["run_id"], 91);
    }

    #[test]
    fn every_status_state_maps_to_cdevents_and_an_otel_result() {
        assert_eq!(status_event("pending"), (STARTED, None));
        assert_eq!(status_event("success"), (FINISHED, Some("success")));
        assert_eq!(status_event("failure"), (FINISHED, Some("failure")));
        assert_eq!(status_event("error"), (FINISHED, Some("error")));
        let f = status_fact(&at(), &status("cake/slice", "error", "could not reach"), &["cake/slice".into()], NOW);
        assert_eq!(f["gh"], json!({"state": "error"}));
        assert_eq!(f["required"], true);
        assert_eq!(f["source"], "github.status");
        assert_eq!(f["app"], "bot");
    }

    #[test]
    fn the_combined_status_rolls_up_the_contexts() {
        assert_eq!(combined_status(&[]), "pending");
        assert_eq!(combined_status(&["success", "success"]), "success");
        assert_eq!(combined_status(&["success", "pending"]), "pending");
        assert_eq!(combined_status(&["pending", "failure"]), "failure");
        assert_eq!(combined_status(&["success", "error"]), "failure");
    }

    #[test]
    fn a_required_context_that_never_reported_is_expected_and_blocks_the_merge() {
        let facts = pr_facts(
            &at(),
            &[run(1, "build", "completed", Some("success"))],
            &[status("cake/slice", "success", "")],
            &["build".into(), "cake/slice".into(), "test".into()],
            NOW,
        );
        let expected: Vec<&Value> = facts.iter().filter(|f| f["kind"] == "CiExpected").collect();
        assert_eq!(expected.len(), 1, "{facts:?}");
        assert_eq!(expected[0]["name"], "test");
        assert_eq!(expected[0]["id"], "gh:o/r@abc:expected:test");
        assert_eq!(expected[0]["cdevents"], Value::Null);
        assert_eq!(expected[0]["action"], "unblock");
        assert!(merge_blocked(&facts.iter().collect::<Vec<_>>()));
        let green = pr_facts(&at(), &[run(1, "build", "completed", Some("success"))], &[], &["build".into()], NOW);
        assert!(!merge_blocked(&green.iter().collect::<Vec<_>>()));
        let red = pr_facts(&at(), &[run(1, "build", "completed", Some("failure"))], &[], &["build".into()], NOW);
        assert!(merge_blocked(&red.iter().collect::<Vec<_>>()));
    }

    #[test]
    fn a_rerun_keeps_only_the_latest_run_of_a_name() {
        let facts = pr_facts(
            &at(),
            &[run(1, "build", "completed", Some("failure")), run(5, "build", "completed", Some("success"))],
            &[],
            &[],
            NOW,
        );
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0]["check_run_id"], 5);
    }

    fn cr(name: &str, conclusion: &str) -> Class {
        classify(name, "", Raw::CheckRun { status: "completed", conclusion: Some(conclusion), stuck: false })
    }

    #[test]
    fn the_classification_asks_whether_a_rerun_of_the_same_sha_could_change_it() {
        // static failures are the code's
        for name in ["check / clippy", "cargo fmt", "nix flake check", "typecheck", "schema diff", "gitleaks"] {
            let c = cr(name, "failure");
            assert_eq!((c.code_caused, c.action), (Some(true), Some(Verb::Fix)), "{name}: {c:?}");
            assert_eq!(c.band, "static", "{name}");
        }
        // a deterministic test failure is the code's
        assert_eq!(cr("cargo test", "failure").action, Some(Verb::Fix));
        assert_eq!(cr("cargo test", "failure").code_caused, Some(true));
        // what a rerun could change
        for conclusion in ["timed_out", "cancelled", "stale"] {
            let c = cr("cargo test", conclusion);
            assert_eq!((c.code_caused, c.action), (Some(false), Some(Verb::Rerun)), "{conclusion}");
            assert_eq!(c.concern, "tests");
        }
        let e = classify("ci/barnburner", "", Raw::Status { state: "error" });
        assert_eq!((e.code_caused, e.action), (Some(false), Some(Verb::Rerun)));
        let infra = cr("self-hosted runner health", "failure");
        assert_eq!((infra.concern.as_str(), infra.code_caused), ("infrastructure", Some(false)));
        let audit = cr("npm audit", "failure");
        assert_eq!((audit.concern.as_str(), audit.action), ("security", Some(Verb::Rerun)));
        assert_eq!(cr("cargo audit", "failure").action, Some(Verb::Fix), "a pinned audit is the code's");
        // the rest
        assert_eq!(cr("deploy preview", "action_required").action, Some(Verb::Act));
        assert_eq!(classify("test", "", Raw::Expected).action, Some(Verb::Unblock));
        let s = classify("cake/slice", "", Raw::Status { state: "failure" });
        assert_eq!((s.concern.as_str(), s.action), ("build", Some(Verb::Fix)), "an unmatched failure is build");
        // nothing to do for a pass or a check still going
        for c in [cr("cargo test", "success"), cr("cargo test", "skipped"), cr("cargo test", "neutral")] {
            assert_eq!((c.code_caused, c.action), (None, None));
        }
        let going = classify("cargo test", "", Raw::CheckRun { status: "in_progress", conclusion: None, stuck: false });
        assert_eq!(going.action, None);
        let pending = classify("cake/slice", "", Raw::Status { state: "pending" });
        assert_eq!((pending.concern.as_str(), pending.action), ("other", None), "unmatched and not failing is other");
    }

    #[test]
    fn a_flaky_failure_goes_to_rerun() {
        let flaky = classify(
            "cargo test",
            "The runner has received a shutdown signal",
            Raw::CheckRun { status: "completed", conclusion: Some("failure"), stuck: false },
        );
        assert_eq!((flaky.code_caused, flaky.action), (Some(false), Some(Verb::Rerun)));
        let lost = classify("e2e", "lost communication with the server", Raw::Status { state: "failure" });
        assert_eq!(lost.action, Some(Verb::Rerun));
        // a static concern is the code's whatever its excerpt says
        let lint = classify(
            "clippy",
            "network timeout",
            Raw::CheckRun { status: "completed", conclusion: Some("failure"), stuck: false },
        );
        assert_eq!(lint.action, Some(Verb::Fix));
        // queued with no runner for over ten minutes is infrastructure
        let mut q = run(3, "cargo test", "queued", None);
        q["started_at"] = json!(iso(NOW - 601));
        let f = check_run_fact(&at(), &q, &[], NOW);
        assert_eq!((f["concern"].as_str(), f["action"].as_str()), (Some("infrastructure"), Some("rerun")));
        q["started_at"] = json!(iso(NOW - 60));
        assert_eq!(check_run_fact(&at(), &q, &[], NOW)["action"], Value::Null);
    }

    #[test]
    fn each_check_goes_to_its_concern() {
        for (name, concern) in [
            ("check / clippy", "style"),
            ("rustfmt", "style"),
            ("nix flake check", "build"),
            ("cargo check", "build"),
            ("cargo test", "tests"),
            ("CodeQL", "security"),
            ("openapi breaking changes", "contracts"),
            ("deploy pages", "delivery"),
            ("dbt freshness", "data"),
            ("registry login", "infrastructure"),
        ] {
            assert_eq!(cr(name, "failure").concern, concern, "{name}");
        }
        assert_eq!(cr("cake/slice", "success").concern, "other");
        assert_eq!(cr("cake/slice", "failure").concern, "build");
    }

    fn fact(repo: &str, pr: u64, name: &str, conclusion: &str, required: bool) -> Value {
        let mut p = at();
        p.repo = repo.into();
        p.pr = pr;
        let req: Vec<String> = if required { vec![name.into()] } else { vec![] };
        check_run_fact(&p, &run(pr, name, "completed", Some(conclusion)), &req, NOW)
    }

    #[test]
    fn a_cell_shows_the_worst_of_its_facts_with_a_count() {
        let facts = vec![
            fact("o/a", 1, "cargo test", "success", false),
            fact("o/a", 2, "cargo test", "cancelled", false),
            fact("o/a", 3, "cargo test", "failure", false),
            fact("o/a", 4, "integration test", "failure", false),
            fact("o/b", 5, "cargo test", "success", true),
        ];
        let g = grid(&facts);
        let tests = g["bands"][1]["concerns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["concern"] == "tests")
            .unwrap()
            .clone();
        assert_eq!(tests["cells"]["o/a"]["worst"], "fix");
        assert_eq!(tests["cells"]["o/a"]["count"], 2);
        assert_eq!(tests["cells"]["o/a"]["rows"].as_array().unwrap().len(), 3, "every fact that does not pass");
        assert_eq!(tests["cells"]["o/b"]["worst"], "pass");
        assert_eq!(tests["cells"]["o/b"]["count"], 1);
        assert_eq!(g["bands"][0]["band"], "static");
        assert_eq!(g["bands"][0]["concerns"][0]["concern"], "build");
        assert!(g["bands"][1]["concerns"].as_array().unwrap().iter().all(|c| c["concern"] != "other"));
        assert_eq!(g["repos"], json!(["o/a", "o/b"]));
        assert_eq!(rank("fix") > rank("unblock") && rank("unblock") > rank("act"), true);
        assert!(rank("act") > rank("rerun") && rank("rerun") > rank("pending") && rank("pending") > rank("pass"));
    }

    #[test]
    fn merge_blocking_rows_come_first() {
        let facts = vec![
            fact("o/a", 1, "cargo test", "failure", false),
            fact("o/a", 2, "cargo test", "cancelled", true),
            fact("o/a", 3, "e2e test", "failure", false),
        ];
        let refs: Vec<&Value> = facts.iter().collect();
        let c = cell(&refs);
        let rows = c["rows"].as_array().unwrap();
        assert_eq!(rows[0]["pr"], 2, "required first, though a rerun is less bad than a fix: {c}");
        assert_eq!(rows[0]["blocks_merge"], true);
        assert_eq!(rows[1]["blocks_merge"], false);
        assert_eq!(rows[0]["action"]["path"], "/api/ci/rerun");
        assert_eq!(rows[0]["action"]["body"], json!({"repo": "o/a", "run_id": 92, "kind": "actions_run"}));
        assert_eq!(rows[1]["action"]["verb"], "To fix");
        assert_eq!(rows[1]["action"]["href"], "https://github.com/o/r/pull/7");
    }

    #[test]
    fn the_rerun_dry_run_sends_nothing() {
        let mut sent = 0;
        let v = rerun(
            &mut |_r: &cake_gh::Request| {
                sent += 1;
                Ok((201, Value::Null))
            },
            "o/r",
            42,
            false,
            false,
        )
        .unwrap();
        assert_eq!(sent, 0);
        assert_eq!(v["apply"], false);
        assert_eq!(v["would"], "POST /repos/o/r/check-runs/42/rerequest");
        assert_eq!(v["apply_line"], "cake ci rerun o/r 42 --apply");
        let mut paths = vec![];
        let v = rerun(
            &mut |r: &cake_gh::Request| {
                paths.push(format!("{} {}", r.method, r.path));
                Ok((201, Value::Null))
            },
            "o/r",
            9,
            true,
            true,
        )
        .unwrap();
        assert_eq!(paths, ["POST /repos/o/r/actions/runs/9/rerun-failed-jobs"]);
        assert_eq!(v["apply"], true);
        assert!(rerun(&mut |_r: &cake_gh::Request| panic!("sent"), "o/../x", 1, false, true).is_err());
        assert!(!valid_repo("o/r/x") && !valid_repo("o") && !valid_repo("./r") && valid_repo("bdelanghe/cake"));
    }

    #[test]
    fn a_read_carries_over_finished_heads_and_keeps_other_owners() {
        let snapshot = json!({"repos": [{"repo": "r", "pulls": [{"number": 7}]}],
                              "no_wip": [{"repo": "s", "pulls": [{"number": 8}]}]});
        assert_eq!(open_prs("o", &snapshot), [("o/r".to_string(), 7), ("o/s".to_string(), 8)]);
        let kept = fact("o/r", 7, "build", "success", false);
        let theirs = fact("x/y", 1, "build", "failure", false);
        let mut asked = vec![];
        let o = ingest_owner(
            &mut |r: &cake_gh::Request| {
                asked.push(r.path.clone());
                let p = r.path.as_str();
                Ok(match p {
                    "/repos/o/r/pulls/7" => (200, json!({"state": "open", "user": {"login": "o"}, "head": {"sha": "abc"}, "base": {"ref": "main"}})),
                    "/repos/o/s/pulls/8" => (200, json!({"state": "open", "user": {"login": "o"}, "head": {"sha": "def"}, "base": {"ref": "main"}, "html_url": "https://github.com/o/s/pull/8"})),
                    _ if p.starts_with("/repos/o/s/rules/branches/main") => (200, json!([])),
                    "/repos/o/s/branches/main/protection/required_status_checks" => (200, json!({"contexts": ["ghost"]})),
                    _ if p.starts_with("/repos/o/s/commits/def/check-runs") => (200, json!({"total_count": 1, "check_runs": [run(3, "cargo test", "completed", Some("failure"))]})),
                    _ if p.starts_with("/repos/o/s/commits/def/status") => (200, json!({"state": "pending", "statuses": []})),
                    _ => (404, Value::Null),
                })
            },
            "o",
            &snapshot,
            &[kept.clone(), theirs.clone()],
            NOW,
        );
        assert!(o.failed.is_empty(), "{:?}", o.failed);
        assert_eq!((o.read, o.kept), (1, 1));
        assert!(!asked.iter().any(|p| p.starts_with("/repos/o/r/commits")), "an unchanged finished head is not read: {asked:?}");
        assert_eq!(o.facts[0], theirs, "another owner's facts stay");
        assert!(o.facts.contains(&kept));
        assert!(o.facts.iter().any(|f| f["kind"] == "CiExpected" && f["name"] == "ghost"));
        assert!(o.facts.iter().any(|f| f["repo"] == "o/s" && f["name"] == "cargo test" && f["action"] == "fix"));
    }

    #[test]
    fn empathic_reads_only_his_pull_requests() {
        let snapshot = json!({"repos": [{"repo": "r", "pulls": [{"number": 7}]}]});
        let o = ingest_owner(
            &mut |r: &cake_gh::Request| {
                assert_eq!(r.path, "/repos/empathic/r/pulls/7", "nothing past the pull request is read");
                Ok((200, json!({"state": "open", "user": {"login": "someone"}, "head": {"sha": "abc"}, "base": {"ref": "main"}})))
            },
            "empathic",
            &snapshot,
            &[],
            NOW,
        );
        assert!(o.facts.is_empty());
    }

    #[test]
    fn times_read_back_as_unix_seconds() {
        assert_eq!(unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix(&iso(NOW)), Some(NOW));
        assert_eq!(unix("nope"), None);
    }

    #[test]
    fn the_facts_file_is_written_whole() {
        let d = tempfile::tempdir().unwrap();
        let ui = d.path().join("ui");
        let path = facts_path(&ui);
        assert_eq!(path, d.path().join("ci/facts.jsonl"));
        let facts = vec![fact("o/a", 1, "build", "success", false)];
        write_facts(&path, &facts).unwrap();
        assert_eq!(read_facts(&path), facts);
        assert_eq!(std::fs::read_dir(d.path().join("ci")).unwrap().count(), 1, "no temp file is left");
    }
}
