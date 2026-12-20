//! `cake pr open`: push one plain local branch and open a ready pull request from it.
//!
//! For a change that is no wip's slice (a lock bump, a pin): `cake serve pr` needs a wip and its
//! plan, and `cake stand --push` pushes only a wip or a stood pull request's branch, so such a
//! change had no path through cake and went out as a direct push. Its rules:
//! - Never from a trunk: the head is refused when it is GitHub's default branch (read now), the
//!   remote's recorded default, `--base`, or main, master or trunk ([`cake_core::trunk`]).
//! - Never a wip (`wip/*`): a wip is served as slices (`cake serve pr`).
//! - Never where the push policy requires a signature (policy/push.toml: by default Empathic),
//!   checked against `--github-repo`, the remote's URL and the name GitHub answers. With
//!   `--approval <id>` the push is instead one first push on one of Bobby's signs, sealed and
//!   create only (`pr_open_signed`); none of the rules below about the remote apply to it.
//! - The remote has one URL, and a URL on GitHub names `--github-repo`.
//! - The push is leased: on "no branch" when origin has none, else on origin's commit, and only
//!   as a fast-forward of it. Origin already at the local commit is "nothing to push".
//! - No second pull request: one already open from the head is said, and nothing is sent.
//! - The pull request is ready (no `draft` field), with no reviewers and no assignees.
//! - A dry run unless `apply`: it reads, checks everything above, and says the push and the pull
//!   request it would make.

use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::push_policy::Policy;
use crate::wip_push::{github_name, one_url};

pub struct Opts<'a> {
    pub repo: &'a Path,
    pub remote: &'a str,
    pub github_repo: &'a str,
    /// `gh`, or a loopback fakehub
    pub github: &'a str,
    pub head: &'a str,
    pub base: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub apply: bool,
    /// the push policy's text; `None` is the compiled policy/push.toml (tests pass their own)
    pub push_policy: Option<&'a str>,
    /// `--approval`: the signed first push (`pr_open_signed`) instead of the unsigned one
    pub signed: Option<crate::pr_open_signed::Signed<'a>>,
}

/// What `run` did or would do.
#[derive(Debug)]
pub struct Outcome {
    /// git's arguments for the push; `None`: origin already holds the head's commit
    pub push: Option<Vec<String>>,
    /// the `POST /repos/{o}/{r}/pulls` body
    pub pr: Value,
    /// the pull request opened (`apply`): its number and URL
    pub opened: Option<(u64, String)>,
    /// what a signed run did or would do, in order, said instead of `push` (empty unsigned)
    pub said: Vec<String>,
}

fn git(repo: &Path, a: &[&str]) -> Result<String> {
    let o = Command::new("git").arg("-C").arg(repo).args(a).output()?;
    if !o.status.success() {
        bail!(
            "git {}: {}",
            a.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn send(github: &str, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
    cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: method.into(),
            path,
            body,
            slice: None,
        },
    )
}

pub fn run(o: &Opts) -> Result<Outcome> {
    let gr = cake_sign::repo_name(o.github_repo)?;
    if o.title.trim().is_empty() {
        bail!("pr open needs a --title; nothing was sent");
    }
    if o.head.starts_with("wip/") {
        bail!(
            "pr open: `{}` is a wip, and a wip is served as slices (cake serve pr); nothing was sent",
            o.head
        );
    }
    if let Some(s) = &o.signed {
        return crate::pr_open_signed::run(o, s, &gr);
    }
    let policy = Policy::load(o.push_policy)?;
    let url = one_url(o.repo, o.remote)?;
    let named = github_name(&url);
    if let Some(r) = policy
        .required_for(&gr)
        .or_else(|| named.as_deref().and_then(|n| policy.required_for(n)))
        .or_else(|| policy.required_in_url(&url))
    {
        bail!(
            "{gr} matches {}: nothing there is pushed without a signature from {}, and cake pr open has none; nothing was sent",
            r.describe(),
            r.who()
        );
    }
    match named {
        Some(n) if n != gr.to_ascii_lowercase() => bail!(
            "{} pushes to {n} on GitHub, not to --github-repo {gr}; nothing was sent",
            o.remote
        ),
        None if url.to_ascii_lowercase().contains("github") => bail!(
            "{}'s URL {url:?} mentions GitHub but names no repository cake can read; nothing was sent",
            o.remote
        ),
        _ => {}
    }
    let r = cake_gh::client::repository(o.github, &gr)?;
    let full = r.full_name.map(|n| n.to_ascii_lowercase()).unwrap_or_default();
    if full != gr.to_ascii_lowercase() {
        bail!(
            "GitHub answers {gr} with {full:?}: renamed, transferred or unread, so the pull request would open somewhere --github-repo does not name; nothing was sent"
        );
    }
    if let Some(rule) = policy.required_for(&full) {
        bail!(
            "GitHub answers {gr} with {full}, which matches {}; nothing was sent",
            rule.describe()
        );
    }
    let trunks = cake_core::trunk::trunks(o.repo, o.remote, o.base, &r.default_branch)?;
    cake_core::trunk::refuse("pr open", o.head, &trunks)?;
    let refs = crate::remote_refs::RemoteRefs::new(o.remote, o.github, |args| git(o.repo, args));
    if refs.branch(o.base)?.is_none() {
        bail!("{} has no branch {}; nothing was sent", o.remote, o.base);
    }
    let local = git(
        o.repo,
        &["rev-parse", "--verify", &format!("refs/heads/{}^{{commit}}", o.head)],
    )
    .map_err(|_| anyhow::anyhow!("pr open: no local branch {}; nothing was sent", o.head))?;
    let lease = refs.branch(o.head)?;
    let push = match lease.as_deref() {
        Some(there) if there == local => None,
        lease => {
            if let Some(there) = lease {
                let ff = Command::new("git")
                    .arg("-C")
                    .arg(o.repo)
                    .args(["merge-base", "--is-ancestor", there, &local])
                    .status()?;
                if !ff.success() {
                    bail!(
                        "{}'s {} is at {there}, and the local {} is not a fast-forward of it (fetch it and build on it); nothing was sent",
                        o.remote,
                        o.head,
                        o.head
                    );
                }
            }
            Some(cake_core::trunk::push_args(
                "pr open",
                &cake_core::trunk::Push {
                    remote: o.remote,
                    branch: o.head,
                    lease: lease.unwrap_or(""),
                    source: &local,
                },
                &trunks,
            )?)
        }
    };
    let owner = gr.split('/').next().unwrap_or_default();
    let (st, open) = send(
        o.github,
        "GET",
        format!("/repos/{gr}/pulls?state=open&head={owner}:{}", o.head),
        Value::Null,
    )?;
    if st >= 300 {
        bail!("reading {gr}'s open pull requests answered {st}: {open}; nothing was sent");
    }
    if let Some(p) = open.as_array().and_then(|a| a.first()) {
        bail!(
            "a pull request is already open from {}: #{} {}; nothing was sent",
            o.head,
            p["number"],
            p["html_url"].as_str().unwrap_or("")
        );
    }
    // ready: no `draft` field (cake-gh lib.rs, "every PR opens ready"); no reviewers or assignees
    let pr = json!({"head": o.head, "base": o.base, "title": o.title, "body": o.body});
    if !o.apply {
        return Ok(Outcome {
            push,
            pr,
            opened: None,
            said: Vec::new(),
        });
    }
    if let Some(a) = &push {
        let args: Vec<&str> = a.iter().map(String::as_str).collect();
        git(o.repo, &args)?;
        if refs.branch(o.head)?.as_deref() != Some(local.as_str()) {
            bail!(
                "{} does not hold {local} on {} after the push; no pull request was opened",
                o.remote,
                o.head
            );
        }
    }
    let (st, made) = send(o.github, "POST", format!("/repos/{gr}/pulls"), pr.clone())?;
    if st >= 300 {
        bail!("opening the pull request answered {st}: {made}");
    }
    let n = made["number"].as_u64().unwrap_or(0);
    let link = made["html_url"].as_str().unwrap_or("").to_string();
    Ok(Outcome {
        push,
        pr,
        opened: Some((n, link)),
        said: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Opts, run};
    use crate::remote_refs::tests::{Fixture, REPO};

    #[test]
    fn pr_open_reads_base_and_head_with_rest() {
        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/main", sha);
            fake.set_ref(REPO, "refs/heads/topic/child", sha);
        });
        let head = "topic/child";
        test.git(&["branch", head]);
        let out = run(&Opts {
            repo: test.path(),
            remote: "origin",
            github_repo: REPO,
            github: &test.github,
            head,
            base: "main",
            title: "Read refs",
            body: "",
            apply: false,
            push_policy: None,
            signed: None,
        })
        .unwrap();
        assert!(out.push.is_none());
        assert_eq!(out.pr["head"], head);
    }
}
