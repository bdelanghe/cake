//! `cake pr open`: push one plain local branch and open a ready pull request from it.
//!
//! For a change that is no wip's slice (a lock bump, a pin): `cake serve pr` needs a wip and its
//! plan, and `cake stand --push` pushes only a wip or a stood pull request's branch, so such a
//! change had no path through cake and went out as a direct push. Its rules:
//! - Never from a trunk: the head is refused when it is GitHub's default branch (read now), the
//!   remote's recorded default, `--base`, or main, master or trunk ([`cake_core::trunk`]).
//! - Never a wip (`wip/*`): a wip is served as slices (`cake serve pr`).
//! - Never where the push policy requires a signature (policy/push.toml: by default Empathic),
//!   checked against `--github-repo`, the remote's URL and the name GitHub answers.
//! - The remote has one URL, and a URL on GitHub names `--github-repo`.
//! - The push is leased: on "no branch" when origin has none, else on origin's commit, and only
//!   as a fast-forward of it. Origin already at the local commit is "nothing to push".
//! - No second pull request: one already open from the head is said, and nothing is sent.
//! - The pull request is ready (no `draft` field), with no reviewers and no assignees.
//! - A dry run unless `apply`: it reads, checks everything above, and says the push and the pull
//!   request it would make.
//!
//! With `--hold-exception <intent ref>` (a pull request landed during an org hold under a signed
//! intent): the base is [`staging_branch`] of the default branch, which the bounded-systems
//! auto-merge workflow does not arm (it runs only for pull requests based on the default branch).
//! The staging branch is created at, or fast-forwarded to, the default branch's tip by a leased
//! push just before the head's, never forced; the body ends with `Hold-exception: <intent ref>`
//! and the pull request gets the [`HOLD_EXCEPTION_LABEL`] label, the canonical marker that
//! `cake land` reads to point it at the trunk only just before its merge.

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
    /// `--hold-exception`: the signed intent this pull request lands under during a hold
    pub hold_exception: Option<&'a str>,
}

/// The label that marks a hold-exception pull request: the canonical marker `cake land` reads.
pub const HOLD_EXCEPTION_LABEL: &str = "hold-exception";
/// The body line that names a hold-exception pull request's intent (for people; not read).
pub const HOLD_EXCEPTION_LINE: &str = "Hold-exception:";
/// A hold-exception pull request's base: this, then the default branch's name.
pub const STAGING_PREFIX: &str = "cake-staging/";

/// The staging base of a hold-exception pull request on `default_branch`.
pub fn staging_branch(default_branch: &str) -> String {
    format!("{STAGING_PREFIX}{default_branch}")
}

/// What `run` did or would do.
#[derive(Debug)]
pub struct Outcome {
    /// `--hold-exception`: git's arguments for the push that creates or fast-forwards the staging
    /// base to the default branch's tip; `None`: it is there already, or no hold exception
    pub staging_push: Option<Vec<String>>,
    /// git's arguments for the push; `None`: origin already holds the head's commit
    pub push: Option<Vec<String>>,
    /// the `POST /repos/{o}/{r}/pulls` body
    pub pr: Value,
    /// the pull request opened (`apply`): its number and URL
    pub opened: Option<(u64, String)>,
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
    if o.head.starts_with(STAGING_PREFIX) {
        bail!(
            "pr open: `{}` is a staging base, which moves only to its trunk's tip; nothing was sent",
            o.head
        );
    }
    let Some(base_tip) = refs.branch(o.base)? else {
        bail!("{} has no branch {}; nothing was sent", o.remote, o.base);
    };
    // a hold exception: the base is the staging branch, at the default branch's tip
    let mut staging_push = None;
    let pr_base = match o.hold_exception {
        None => o.base.to_string(),
        Some(intent) => {
            let intent = intent.trim();
            if intent.is_empty() || intent.contains('\n') {
                bail!("--hold-exception needs the intent's reference, on one line; nothing was sent");
            }
            if o.base != r.default_branch {
                bail!(
                    "--hold-exception lands on {}'s default branch {}, not on --base {}; nothing was sent",
                    gr,
                    r.default_branch,
                    o.base
                );
            }
            let staging = staging_branch(o.base);
            if git(o.repo, &["cat-file", "-e", &format!("{base_tip}^{{commit}}")]).is_err() {
                bail!(
                    "this clone lacks {}'s {} tip {base_tip} (fetch it), and the staging base {staging} is moved to it; nothing was sent",
                    o.remote,
                    o.base
                );
            }
            let there = refs.branch(&staging)?;
            if there.as_deref() != Some(base_tip.as_str()) {
                if let Some(t) = &there
                    && git(o.repo, &["merge-base", "--is-ancestor", t, &base_tip]).is_err()
                {
                    bail!(
                        "{}'s {staging} is at {t}, which {} at {base_tip} does not contain: it moves only by a fast-forward, and cake never forces it; nothing was sent",
                        o.remote,
                        o.base
                    );
                }
                staging_push = Some(cake_core::trunk::push_args(
                    "pr open",
                    &cake_core::trunk::Push {
                        remote: o.remote,
                        branch: &staging,
                        lease: there.as_deref().unwrap_or(""),
                        source: &base_tip,
                    },
                    &trunks,
                )?);
            }
            staging
        }
    };
    let body = match o.hold_exception {
        None => o.body.to_string(),
        Some(intent) => {
            let text = o.body.trim_end();
            let gap = if text.is_empty() { "" } else { "\n\n" };
            format!("{text}{gap}{HOLD_EXCEPTION_LINE} {}\n", intent.trim())
        }
    };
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
    let pr = json!({"head": o.head, "base": pr_base, "title": o.title, "body": body});
    if !o.apply {
        return Ok(Outcome {
            staging_push,
            push,
            pr,
            opened: None,
        });
    }
    if let Some(a) = &staging_push {
        let args: Vec<&str> = a.iter().map(String::as_str).collect();
        git(o.repo, &args)?;
        if refs.branch(&pr_base)?.as_deref() != Some(base_tip.as_str()) {
            bail!(
                "{} does not hold {base_tip} on {pr_base} after the push; nothing else was pushed and no pull request was opened",
                o.remote
            );
        }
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
    if o.hold_exception.is_some() {
        let (st, said) = send(
            o.github,
            "POST",
            format!("/repos/{gr}/issues/{n}/labels"),
            json!({ "labels": [HOLD_EXCEPTION_LABEL] }),
        )?;
        if st >= 300 {
            bail!(
                "opened #{n} {link} on {pr_base}, but the label {HOLD_EXCEPTION_LABEL} was not set ({st}: {said}): cake land stops it at its base until it carries the label"
            );
        }
    }
    Ok(Outcome {
        staging_push,
        push,
        pr,
        opened: Some((n, link)),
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
            hold_exception: None,
        })
        .unwrap();
        assert!(out.push.is_none());
        assert_eq!(out.pr["head"], head);
    }
}
