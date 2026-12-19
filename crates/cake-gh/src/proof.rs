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
//! The trailer alone is a stamp, so the proof also verifies what serving owns: the head's tree is
//! the tree the plan bakes the named slice to at the wip the prover stands on (`cake prove` and
//! `serve pr` run in the wip's checkout). A head whose tree differs fails, naming the paths that
//! differ; a slice the plan does not have fails.
//!
//! It is a commit status (`POST /repos/{o}/{r}/statuses/{sha}`, context `cake/slice`), not a check
//! run: GitHub lets only a GitHub App write check runs, and cake sends as a person through gh. A
//! branch rule can require a status context the same way it requires a check.
//!
//! The commits come from one GraphQL read (`pullRequest.commits`, first 100, with
//! `signature.isValid`); a pull request of more than 100 commits is not proven.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use cake_core::change::Proof;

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
    /// its tree's object id
    pub tree: String,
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
            "query": format!("query($owner: String!, $name: String!, $number: Int!) {{ repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ headRefOid commits(first: {MAX_COMMITS}) {{ totalCount nodes {{ commit {{ oid message tree {{ oid }} signature {{ isValid }} }} }} }} }} }} }}"),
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
                tree: c["tree"]["oid"].as_str().unwrap_or("").into(),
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
    status_as(CONTEXT, repo, sha, state, description)
}

/// The shadow status context for a box job.
pub const EVAL_PLANAR_CONTEXT: &str = "eval/planar";

/// Post a shadow status. Home's ruleset requires `eval` from the GitHub Actions app,
/// which this status does not satisfy or replace.
pub fn status_eval_planar(repo: &str, sha: &str, state: &str, description: &str) -> Request {
    status_as(EVAL_PLANAR_CONTEXT, repo, sha, state, description)
}

fn status_as(context: &str, repo: &str, sha: &str, state: &str, description: &str) -> Request {
    Request {
        method: "POST".into(),
        path: format!("/repos/{repo}/statuses/{sha}"),
        body: json!({ "state": state, "context": context, "description": description }),
        slice: None,
    }
}

/// The head commit's slice and tree, when the head names one slice.
pub fn head_slice(p: &PullCommits) -> Option<(String, String)> {
    let c = p.commits.iter().find(|c| c.oid == p.head)?;
    Some((slice_of(&c.message)?, c.tree.clone()))
}

/// The head's tree against what the plan bakes its slice to.
#[derive(Debug, Clone, PartialEq)]
pub enum Tree {
    /// the head's tree is the slice's, baked at `wip`
    Same { slice: String, wip: String },
    /// it is not; `paths` are the paths that differ (empty when they could not be listed)
    Differs { slice: String, wip: String, paths: Vec<String> },
    /// the plan at `wip` has no slice of that name
    NotPlanned { slice: String, wip: String },
}

/// [`verdict`], and the head's tree: a pull request whose commits all name their slice passes
/// only when its head's tree is the one the plan bakes. `None`: the head names no one slice, which
/// [`verdict`] already fails.
pub fn verdict_tree(p: &PullCommits, t: Option<&Tree>) -> (&'static str, String) {
    let (state, description) = verdict(p);
    if state != "success" {
        return (state, description);
    }
    let short = |w: &str| w[..w.len().min(7)].to_string();
    match t {
        None => ("failure", "its head names no one slice (Cake-Slice)".into()),
        Some(Tree::Same { slice, wip }) => (
            "success",
            cut(&format!("tree is slice {slice} at wip {}; {description}", short(wip))),
        ),
        Some(Tree::Differs { slice, wip, paths }) => {
            let listed = match paths.as_slice() {
                [] => "the paths could not be listed".to_string(),
                [a] => a.clone(),
                [a, b] => format!("{a}, {b}"),
                [a, b, rest @ ..] => format!("{a}, {b} (+{} more)", rest.len()),
            };
            ("failure", cut(&format!("tree is not slice {slice} at wip {}: {listed}", short(wip))))
        }
        Some(Tree::NotPlanned { slice, wip }) => (
            "failure",
            cut(&format!("names slice {slice}, which the plan at wip {} does not have", short(wip))),
        ),
    }
}

/// Read pull request `number` with `send`, check its head's tree with `tree` (given the head's
/// slice and tree), and make the status request its proof makes.
pub fn prove(
    send: &mut dyn FnMut(&Request) -> Result<(u16, Value)>,
    repo: &str,
    number: u64,
    tree: &mut dyn FnMut(&str, &str, &str) -> Result<Tree>,
) -> Result<(PullCommits, Request)> {
    let (code, reply) = send(&query(repo, number)?)?;
    if code >= 300 {
        bail!("{repo}#{number}: the read of its commits answered {code}: {reply}");
    }
    let p = read(&reply)?;
    let t = match head_slice(&p) {
        Some((slice, t)) => Some(tree(&slice, &t, &p.head)?),
        None => None,
    };
    let (state, description) = verdict_tree(&p, t.as_ref());
    let r = status(repo, &p.head, state, &description);
    Ok((p, r))
}

/// The second context: the slice is the kind of change its intent claims (Bobby, 2026-12-18: cake
/// derives from the qual before the implementation). The type is only ever the intent's
/// `change:<type>` claim; the diff is proven against it and never read to choose one. `cake/slice`
/// and `cake/type` are independent: one proves the head is the planned slice, the other that the
/// slice is the change it says.
pub const TYPE_CONTEXT: &str = "cake/type";

/// What `cake/type` is decided from.
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    /// no claim could be read, and why: the head names no one slice, the plan lacks it, it has no
    /// intent, or the records could not be read
    Unread(String),
    /// the slice's intent (its id) claims no `change:` type
    NoClaim { intent: String },
    /// it claims `change`, a type cake proves statically (docs, test), but the check could not
    /// run, and why (the head is not the baked slice)
    Unchecked { change: String, why: String },
    /// it claims `change`; `proof` is cake's static check, `None` for a type proven by test runs
    Claimed { change: String, proof: Option<Proof> },
}

/// The `cake/type` status: `success` or `failure` only for a claim cake proves statically and
/// checked; every other case is `pending`, never `success`, whatever the diff looks like.
pub fn verdict_type(t: &Type) -> (&'static str, String) {
    let (state, d) = match t {
        Type::Unread(why) => ("pending", format!("no claim read: {why}")),
        Type::NoClaim { intent } => {
            let id: String = intent.chars().take(8).collect();
            ("pending", format!("no change: claim on intent {id}"))
        }
        Type::Unchecked { change, why } => ("pending", format!("claimed {change}; not checked: {why}")),
        Type::Claimed { change, proof: None } => ("pending", format!("claimed {change}; runs not built yet")),
        Type::Claimed { change, proof: Some(p) } => match p {
            Proof::Holds { .. } => ("success", format!("claimed {change} holds")),
            Proof::Undeclared { domain } => {
                ("pending", format!("claimed {change}; the registry declares no {domain}"))
            }
            Proof::Empty => ("pending", format!("claimed {change}; the slice changes only records")),
            Proof::Outside(o) => {
                let parts: Vec<String> = o
                    .iter()
                    .map(|x| {
                        let listed = match x.runs.as_slice() {
                            [] => String::new(),
                            [a] => a.clone(),
                            [a, b] => format!("{a}, {b}"),
                            [a, b, rest @ ..] => format!("{a}, {b} (+{} more)", rest.len()),
                        };
                        let s = if x.count == 1 { "line is" } else { "lines are" };
                        format!("{} {s} outside {}: {listed}", x.count, x.of)
                    })
                    .collect();
                ("failure", format!("claimed {change}, but {}", parts.join("; ")))
            }
        },
    };
    (state, cut(&d))
}

/// The status request that puts [`verdict_type`] of `t` on `sha` as `cake/type`.
pub fn status_type(repo: &str, sha: &str, t: &Type) -> Request {
    let (state, description) = verdict_type(t);
    status_as(TYPE_CONTEXT, repo, sha, state, &description)
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn status_eval_planar_posts_shadow_context() {
        let sha = "f284969b013f7ddc5d742613bcc0afa515112f49";
        let r = status_eval_planar("o/r", sha, "success", "box job job: exit 0");
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, format!("/repos/o/r/statuses/{sha}"));
        assert_eq!(r.body, json!({
            "state": "success",
            "context": "eval/planar",
            "description": "box job job: exit 0",
        }));
    }
}
