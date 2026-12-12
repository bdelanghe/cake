//! `cake/slice`: the proof cake leaves on a pull request it serves (Bobby, 2026-12-10: "proven
//! would be best"). It passes only when every commit of the pull request names exactly one slice
//! in a `Cake-Slice` trailer.
//!
//! A signature is not part of the proof. A slice's commits are unsigned on purpose, so the same
//! wip and plan give the same commits, and what reaches the trunk is signed when it lands
//! (docs/signing.md, "Who signs what"). A proof that asked for a signature failed on every slice
//! cake serves, so `cake/slice` was red on every pull request until it landed. The read still
//! carries `signature.isValid`, and the description says how many commits are signed.
//!
//! It is a commit status (`POST /repos/{o}/{r}/statuses/{sha}`, context `cake/slice`), not a check
//! run: GitHub lets only a GitHub App write check runs, and cake sends as a person through gh. A
//! branch rule can require a status context the same way it requires a check.
//!
//! The commits come from one GraphQL read (`pullRequest.commits`, first 100, with
//! `signature.isValid`); a pull request of more than 100 commits is not proven.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::Request;

/// The status context.
pub const CONTEXT: &str = "cake/slice";
/// The most commits one read proves.
pub const MAX_COMMITS: u64 = 100;
/// GitHub cuts a status description at 140 characters.
const DESCRIPTION_MAX: usize = 140;

/// One commit of a pull request, as the proof reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    pub oid: String,
    pub message: String,
    /// GitHub verified its signature (`signature.isValid`); false when it has none.
    pub verified: bool,
}

/// What one read of a pull request gives the proof.
#[derive(Debug, Clone, PartialEq)]
pub struct PullCommits {
    /// the head commit, where the status goes
    pub head: String,
    pub commits: Vec<Commit>,
    /// how many commits GitHub counts on the pull request
    pub total: u64,
}

/// The read of pull request `number` in `repo` (`owner/name`): its head and its first 100
/// commits with their messages and whether their signatures are valid.
pub fn query(repo: &str, number: u64) -> Result<Request> {
    let Some((owner, name)) = repo.split_once('/') else {
        bail!("{repo}: a repository is owner/name");
    };
    Ok(Request {
        method: "POST".into(),
        path: "/graphql".into(),
        body: json!({
            "query": format!("query($owner: String!, $name: String!, $number: Int!) {{ repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ headRefOid commits(first: {MAX_COMMITS}) {{ totalCount nodes {{ commit {{ oid message signature {{ isValid }} }} }} }} }} }} }}"),
            "variables": { "owner": owner, "name": name, "number": number },
        }),
        slice: None,
    })
}

/// The reply to [`query`], read.
pub fn read(reply: &Value) -> Result<PullCommits> {
    if let Some(e) = reply.get("errors").filter(|e| !e.is_null()) {
        bail!("GitHub refused the read: {e}");
    }
    let pr = &reply["data"]["repository"]["pullRequest"];
    let Some(head) = pr["headRefOid"].as_str() else {
        bail!("no pull request in the reply: {reply}");
    };
    let total = pr["commits"]["totalCount"].as_u64().unwrap_or(0);
    let commits = pr["commits"]["nodes"]
        .as_array()
        .map(|n| n.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|n| {
            let c = &n["commit"];
            Commit {
                oid: c["oid"].as_str().unwrap_or("").into(),
                message: c["message"].as_str().unwrap_or("").into(),
                verified: c["signature"]["isValid"].as_bool().unwrap_or(false),
            }
        })
        .collect();
    Ok(PullCommits { head: head.into(), commits, total })
}

/// The one slice a commit message names in its trailers (the last paragraph): `Cake-Slice: <id>`,
/// the key in any case, the id one word. None when it names none, more than one, or an empty id.
pub fn slice_of(message: &str) -> Option<String> {
    let text = message.trim_end();
    let last = text.rsplit("\n\n").next()?;
    // a message of one paragraph has no trailers: its last paragraph is its subject
    if last.len() == text.len() {
        return None;
    }
    let mut named = last.lines().filter_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("Cake-Slice").then(|| v.trim().to_string())
    });
    match (named.next(), named.next()) {
        (Some(id), None) if !id.is_empty() && !id.contains(char::is_whitespace) => Some(id),
        _ => None,
    }
}

/// The status: `success` when every commit names one slice, signed or not, else `failure`, with a
/// description that names the first commit that does not and how many do not. A passing
/// description says how many of the commits are signed.
pub fn verdict(p: &PullCommits) -> (&'static str, String) {
    if p.total > MAX_COMMITS || (p.commits.len() as u64) < p.total {
        return (
            "failure",
            format!("{} commits: cake proves at most {MAX_COMMITS}", p.total),
        );
    }
    if p.commits.is_empty() {
        return ("failure", "no commits".into());
    }
    let wrong: Vec<String> = p
        .commits
        .iter()
        .filter_map(|c| {
            let short = &c.oid[..c.oid.len().min(7)];
            slice_of(&c.message)
                .is_none()
                .then(|| format!("{short} names no one slice (Cake-Slice)"))
        })
        .collect();
    let n = p.commits.len();
    let signed = p.commits.iter().filter(|c| c.verified).count();
    let description = match wrong.as_slice() {
        [] if n == 1 && signed == 1 => "its commit names its slice (signed)".to_string(),
        [] if n == 1 => "its commit names its slice (unsigned; signed when it lands)".to_string(),
        [] if signed == n => format!("all {n} commits name their slice (all signed)"),
        [] => format!("all {n} commits name their slice ({signed} signed; signed when it lands)"),
        [one] => one.clone(),
        [first, ..] => format!("{first}; {} of {n} commits fail", wrong.len()),
    };
    let state = if wrong.is_empty() { "success" } else { "failure" };
    (state, cut(&description))
}

fn cut(s: &str) -> String {
    if s.chars().count() <= DESCRIPTION_MAX {
        return s.into();
    }
    let mut t: String = s.chars().take(DESCRIPTION_MAX - 1).collect();
    t.push('…');
    t
}

/// The status request that puts `state` and `description` on `sha` as `cake/slice`.
pub fn status(repo: &str, sha: &str, state: &str, description: &str) -> Request {
    Request {
        method: "POST".into(),
        path: format!("/repos/{repo}/statuses/{sha}"),
        body: json!({ "state": state, "context": CONTEXT, "description": description }),
        slice: None,
    }
}

/// Read pull request `number` with `send`, and the status request its proof makes.
pub fn prove(
    send: &mut dyn FnMut(&Request) -> Result<(u16, Value)>,
    repo: &str,
    number: u64,
) -> Result<(PullCommits, Request)> {
    let (code, reply) = send(&query(repo, number)?)?;
    if code >= 300 {
        bail!("{repo}#{number}: the read of its commits answered {code}: {reply}");
    }
    let p = read(&reply)?;
    let (state, description) = verdict(&p);
    let r = status(repo, &p.head, state, &description);
    Ok((p, r))
}
