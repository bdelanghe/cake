//! `cake release-gate`: is one exact commit proven for a release (a pin, a deploy, a tag)? Reads only.

use anyhow::{Result, bail};
use serde_json::Value;

/// Why `sha` is not proven: empty when it is on `on` and the latest run of every check of `need`,
/// by GitHub Actions on that commit, is a success. Skipped, neutral, pending and absent are not.
pub fn unproven(
    get: &mut dyn FnMut(&str) -> Result<Value>,
    repo: &str,
    sha: &str,
    on: &str,
    need: &[String],
) -> Result<Vec<String>> {
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--sha is a full commit id: a branch or a short id can name another commit later");
    }
    if need.is_empty() {
        bail!("--check NAME (repeatable): name the checks a release needs");
    }
    let mut why = vec![];
    let c = get(&format!("/repos/{repo}/compare/{on}...{sha}"))?;
    match c["status"].as_str() {
        Some("identical" | "behind") => {}
        s => why.push(format!("not on {on} (compare says {})", s.unwrap_or("nothing"))),
    }
    let runs = cake_gh::land::check_runs(
        &mut |p: &str| get(p),
        &format!("/repos/{repo}/commits/{sha}/check-runs"),
    )?;
    let runs = runs["check_runs"].as_array().cloned().unwrap_or_default();
    for n in need {
        // any app may post a check run of this name; only a workflow run of the repo is the proof
        let latest = runs
            .iter()
            .filter(|r| {
                r["name"] == n.as_str()
                    && r["app"]["slug"] == "github-actions"
                    && r["head_sha"] == sha
            })
            .max_by_key(|r| r["id"].as_u64());
        match latest {
            None => why.push(format!("{n}: no run on this commit")),
            Some(r) if r["status"] != "completed" => {
                why.push(format!("{n}: {}", r["status"].as_str().unwrap_or("no status")))
            }
            Some(r) if r["conclusion"] != "success" => why.push(format!(
                "{n}: {}",
                r["conclusion"].as_str().unwrap_or("no conclusion")
            )),
            Some(_) => {}
        }
    }
    Ok(why)
}
