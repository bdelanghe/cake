//! `cake pr open`: push one plain local branch and open a ready pull request from it. `cake pr
//! push`: the same push, and no pull request.
//!
//! For a change that is no wip's slice (a lock bump, a pin): `cake serve pr` needs a wip and its
//! plan, and `cake stand --push` pushes only a wip or a stood pull request's branch, so such a
//! change had no path through cake and went out as a direct push. Its rules:
//! - Never from a trunk: the head is refused when it is GitHub's default branch (read now), the
//!   remote's recorded default, `--base`, or main, master or trunk ([`cake_core::trunk`]).
//! - Never a wip (`wip/*`): a wip is served as slices (`cake serve pr`).
//! - Never where the push policy requires a signature (policy/push.toml: by default Empathic),
//!   checked against `--github-repo`, the remote's URL and the name GitHub answers.
//! - The remote has one URL, and a URL on GitHub names `--github-repo`; a URL off GitHub is the
//!   one the push goes to, or nothing is sent.
//! - The push is plain: no force and no lease in any form ([`cake_core::trunk::plain_push_args`]).
//!   It goes only where origin has no branch, or as a fast-forward of origin's, checked before
//!   anything is sent. Origin already at the local commit is "nothing to push".
//! - The push runs from a sealed scratch repository holding the one commit
//!   ([`cake_core::seal`]), to the URL built from `--github-repo`, and is read back: origin must
//!   hold the commit after it, or nothing more happens.
//! - `pr open` only: no second pull request (one already open from the head is said, and nothing
//!   is sent), and the pull request is ready (no `draft` field), with no reviewers and no
//!   assignees.
//! - A dry run unless `apply`: it reads, checks everything above, and says the push (and, for
//!   `pr open`, the pull request) it would make.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::push_policy::Policy;
use crate::remote_refs::RemoteRefs;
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
}

/// What `cake pr push` takes: the part of [`Opts`] the push uses.
#[derive(Clone, Copy)]
pub struct PushOpts<'a> {
    pub repo: &'a Path,
    pub remote: &'a str,
    pub github_repo: &'a str,
    /// `gh`, or a loopback fakehub
    pub github: &'a str,
    pub head: &'a str,
    pub base: &'a str,
    pub apply: bool,
    /// the push policy's text; `None` is the compiled policy/push.toml (tests pass their own)
    pub push_policy: Option<&'a str>,
    /// the local ref whose commit is pushed; `None` is the local branch `head`. `cake queue
    /// drain` names the queued ref here, so no local branch is made or moved
    pub source: Option<&'a str>,
}

impl<'a> Opts<'a> {
    fn push_opts(&self) -> PushOpts<'a> {
        PushOpts {
            repo: self.repo,
            remote: self.remote,
            github_repo: self.github_repo,
            github: self.github,
            head: self.head,
            base: self.base,
            apply: self.apply,
            push_policy: self.push_policy,
            source: None,
        }
    }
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
}

/// What [`push`] did or would do.
#[derive(Debug)]
pub struct Pushed {
    /// git's arguments for the push, run in the sealed scratch repository; `None`: origin already
    /// holds the head's commit
    pub push: Option<Vec<String>>,
    /// the head's full commit id
    pub commit: String,
}

fn git(repo: &Path, a: &[&str]) -> Result<String> {
    run_git(cake_core::pinned_tools::account_git()?, repo, a)
}

/// [`git`] for a call that reaches the remote (fetch, push, ls-remote): the transport git.
fn git_remote(repo: &Path, a: &[&str]) -> Result<String> {
    run_git(cake_core::pinned_tools::account_transport_git()?, repo, a)
}

fn run_git(mut cmd: std::process::Command, repo: &Path, a: &[&str]) -> Result<String> {
    let o = cmd.arg("-C").arg(repo).args(a).output()?;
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

/// The push, ready to run: the sealed commit, the URL and git's arguments.
struct Plain {
    sealed: cake_core::seal::SealedRepo,
    target: String,
    args: Vec<String>,
}

/// The push half, checked: everything is read and refused or allowed, nothing is sent.
struct Checked<'a> {
    what: &'static str,
    o: PushOpts<'a>,
    /// `--github-repo`, as `cake_sign::repo_name` reads it
    gr: String,
    /// the head's full commit id
    local: String,
    /// `None`: origin already holds `local`
    plain: Option<Plain>,
}

/// The push half's checks, in order: the branch is a branch and no trunk of every repository, no
/// wip, the push policy, one URL, the GitHub name, the trunk, the base, the local commit, and
/// origin's branch (none, the commit, or an ancestor of it). When a push is needed, the commit
/// is adopted into a sealed scratch repository and the plain push's arguments are built.
fn check<'a>(what: &'static str, o: PushOpts<'a>) -> Result<Checked<'a>> {
    let gr = cake_sign::repo_name(o.github_repo)?;
    // a refspec, an option or main, master or trunk is refused before anything is read
    cake_core::trunk::refuse::<&str>(what, o.head, &[])?;
    if o.head.starts_with("wip/") {
        bail!(
            "{what}: `{}` is a wip, and a wip is served as slices (cake serve pr); nothing was sent",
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
            "{gr} matches {}: nothing there is pushed without a signature from {}, and cake {what} has none; nothing was sent",
            r.describe(),
            r.who()
        );
    }
    match named {
        Some(ref n) if *n != gr.to_ascii_lowercase() => bail!(
            "{} pushes to {n} on GitHub, not to --github-repo {gr}; nothing was sent",
            o.remote
        ),
        None if url.to_ascii_lowercase().contains("github") => bail!(
            "{}'s URL {url:?} mentions GitHub but names no repository cake can read; nothing was sent",
            o.remote
        ),
        _ => {}
    }
    // the push goes to the URL built from --github-repo, never to the remote's: a remote off
    // GitHub is read below, so it must be that same place
    let target = cake_core::seal::remote_url(&gr)?;
    if named.is_none() && url != target {
        bail!(
            "{what}: {}'s URL {url:?} is not GitHub's {gr}, where the push would go; nothing was sent",
            o.remote
        );
    }
    let r = cake_gh::client::repository(o.github, &gr)?;
    let full = r.full_name.map(|n| n.to_ascii_lowercase()).unwrap_or_default();
    if full != gr.to_ascii_lowercase() {
        bail!(
            "GitHub answers {gr} with {full:?}: renamed, transferred or unread, so the push would go somewhere --github-repo does not name; nothing was sent"
        );
    }
    if let Some(rule) = policy.required_for(&full) {
        bail!(
            "GitHub answers {gr} with {full}, which matches {}; nothing was sent",
            rule.describe()
        );
    }
    let trunks = cake_core::trunk::trunks(o.repo, o.remote, o.base, &r.default_branch)?;
    cake_core::trunk::refuse(what, o.head, &trunks)?;
    let refs = RemoteRefs::new(o.remote, o.github, |args| git_remote(o.repo, args));
    if refs.branch(o.base)?.is_none() {
        bail!("{} has no branch {}; nothing was sent", o.remote, o.base);
    }
    let from = match o.source {
        Some(r) => r.to_string(),
        None => format!("refs/heads/{}", o.head),
    };
    if !from.starts_with("refs/") || from.contains(char::is_whitespace) {
        bail!("{what}: `{from}` is not a full ref name; nothing was sent");
    }
    let local = git(o.repo, &["rev-parse", "--verify", &format!("{from}^{{commit}}")]).map_err(|_| {
        match o.source {
            Some(_) => anyhow::anyhow!("{what}: no local {from} for {}; nothing was sent", o.head),
            None => anyhow::anyhow!("{what}: no local branch {}; nothing was sent", o.head),
        }
    })?;
    let there = refs.branch(o.head)?;
    let plain = match there.as_deref() {
        Some(t) if t == local => None,
        there => {
            if let Some(t) = there {
                let ff = cake_core::seal::status_redacted(
                    cake_core::pinned_tools::account_git()?
                        .arg("-C")
                        .arg(o.repo)
                        .args(["merge-base", "--is-ancestor", t, &local]),
                )?;
                if !ff.success() {
                    bail!(
                        "{}'s {} is at {t}, and the local {} is not a fast-forward of it (fetch it and build on it); nothing was sent",
                        o.remote,
                        o.head,
                        o.head
                    );
                }
            }
            // the commit goes into a fresh scratch repository by its full id, and is pushed from
            // there: nothing in the clone's configuration or refs can send, or stand in for,
            // another commit or another place (as `land_prs::restack_push_to`)
            // the scratch repository's git runs in the scratch directory, so the clone is named
            // by its whole path: `.` there would be the scratch repository itself
            let from = o
                .repo
                .canonicalize()
                .with_context(|| format!("{what}: find {}", o.repo.display()))?;
            let sealed =
                cake_core::seal::Scratch::new(&crate::cli::account_home()?)?.adopt(&from, &local)?;
            let args =
                cake_core::trunk::plain_push_args(what, &sealed, &target, o.head, &trunks)?;
            Some(Plain {
                sealed,
                target,
                args,
            })
        }
    };
    Ok(Checked {
        what,
        o,
        gr,
        local,
        plain,
    })
}

impl Checked<'_> {
    /// The push half's send: only with `apply`, the push and its read-back. Without `apply`, or
    /// with nothing to push, nothing is sent.
    fn send(self) -> Result<Pushed> {
        let Checked {
            what,
            o,
            local,
            plain,
            ..
        } = self;
        let Some(p) = plain else {
            return Ok(Pushed {
                push: None,
                commit: local,
            });
        };
        if !o.apply {
            return Ok(Pushed {
                push: Some(p.args),
                commit: local,
            });
        }
        let out = p
            .sealed
            .transport()?
            .args(&p.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        if !out.status.success() {
            bail!(
                "{what}: git could not send {local} to {}; no pull request was opened ({})",
                o.head,
                cake_core::seal::redact(String::from_utf8_lossy(&out.stderr).trim())
            );
        }
        let refs = RemoteRefs::new(o.remote, o.github, |args| git_remote(o.repo, args));
        let got = refs.branch(o.head)?;
        if got.as_deref() != Some(local.as_str()) {
            bail!(
                "{what}: {} holds {} on {} after the push, not {local}; no pull request was opened",
                o.remote,
                got.as_deref().unwrap_or("no branch"),
                o.head
            );
        }
        p.sealed.confirm(&p.target, o.head).with_context(|| {
            format!("{what}: the push's URL does not hold {local} on {} after the push; no pull request was opened", o.head)
        })?;
        Ok(Pushed {
            push: Some(p.args),
            commit: local,
        })
    }
}

/// The commit `remote` holds on `branch`, read the way the push half reads it; `None`: it has no
/// such branch. Nothing is sent. `cake queue drain` reads the head it must not move with this.
pub fn remote_branch(repo: &Path, remote: &str, github: &str, branch: &str) -> Result<Option<String>> {
    cake_core::trunk::refuse::<&str>("remote branch", branch, &[])?;
    RemoteRefs::new(remote, github, |args: &[&str]| git_remote(repo, args)).branch(branch)
}

/// Whether `old` is an ancestor of `new` in `repo`: `Some(false)` is git's own "no", and `None`
/// is any other failure (a commit the clone does not hold), which is not an answer.
pub fn ancestor(repo: &Path, old: &str, new: &str) -> Result<Option<bool>> {
    let o = cake_core::pinned_tools::account_git()?
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", old, new])
        .stdin(Stdio::null())
        .output()?;
    Ok(match o.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    })
}

/// Brings what `place` holds under `spec` into `repo`: one fetch, through the one fetch wrapper
/// and the transport git, with no tags. `place` is a remote's name or a URL. A place or a spec
/// that could be read as an option, and a spec that forces, are refused. `cake queue drain`
/// brings a queued head, and origin's head for its branch, with this.
pub fn bring(repo: &Path, place: &str, spec: &str) -> Result<()> {
    if place.is_empty() || place.starts_with('-') || spec.starts_with('-') || spec.starts_with('+') {
        bail!("`{place}` `{spec}` is not a place and a ref to bring; nothing was read");
    }
    git_remote(repo, &cake_core::git_guard::fetch(&["--no-tags", "--", place, spec]))?;
    Ok(())
}

/// The refs `place` holds that match `patterns`, as `(name, id)`, by the transport git. Every
/// line of the answer must be a whole object id and a name: one that is not is an error, never
/// skipped.
pub fn held(repo: &Path, place: &str, patterns: &[&str]) -> Result<Vec<(String, String)>> {
    if place.is_empty() || place.starts_with('-') {
        bail!("`{place}` is not a place to read; nothing was read");
    }
    let mut a = vec!["ls-remote", "--", place];
    a.extend_from_slice(patterns);
    let out = git_remote(repo, &a)?;
    let mut refs = Vec::new();
    for line in out.lines() {
        match line.split_once('\t') {
            Some((id, name)) if cake_core::queue::is_id(id) && !name.is_empty() => {
                refs.push((name.to_string(), id.to_string()));
            }
            _ => bail!("{place} answered a line that is no object id and ref name: {line:?}; nothing was sent"),
        }
    }
    Ok(refs)
}

/// `cake pr push`: the push half alone. Dry unless `apply`.
pub fn push(o: PushOpts) -> Result<Pushed> {
    check("pr push", o)?.send()
}

/// `cake pr open`: the push half's checks, the open half's checks (the title, no pull request
/// open from the head), then, with `apply`, the push and its read-back, then the pull request.
/// Nothing is sent until every check has passed.
pub fn run(o: &Opts) -> Result<Outcome> {
    if o.title.trim().is_empty() {
        bail!("pr open needs a --title; nothing was sent");
    }
    let checked = check("pr open", o.push_opts())?;
    let gr = checked.gr.clone();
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
    let pushed = checked.send()?;
    if !o.apply {
        return Ok(Outcome {
            push: pushed.push,
            pr,
            opened: None,
        });
    }
    let (st, made) = send(o.github, "POST", format!("/repos/{gr}/pulls"), pr.clone())?;
    if st >= 300 {
        bail!("opening the pull request answered {st}: {made}");
    }
    let n = made["number"].as_u64().unwrap_or(0);
    let link = made["html_url"].as_str().unwrap_or("").to_string();
    Ok(Outcome {
        push: pushed.push,
        pr,
        opened: Some((n, link)),
    })
}

/// The line that runs `args` (cake's own, after `cake`) again with `--apply`, each word quoted
/// for a shell where it needs it.
pub fn to_act(args: &[String]) -> String {
    let quoted: Vec<String> = args
        .iter()
        .map(|a| {
            if a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@".contains(c)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect();
    format!("cake {} --apply", quoted.join(" "))
}

#[cfg(test)]
mod tests {
    use super::{Opts, PushOpts, push, run};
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
        })
        .unwrap();
        assert!(out.push.is_none());
        assert_eq!(out.pr["head"], head);
    }

    #[test]
    fn pr_push_reads_base_and_head_with_rest() {
        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/main", sha);
            fake.set_ref(REPO, "refs/heads/topic/child", sha);
        });
        let head = "topic/child";
        test.git(&["branch", head]);
        let out = push(PushOpts {
            repo: test.path(),
            remote: "origin",
            github_repo: REPO,
            github: &test.github,
            head,
            base: "main",
            apply: true,
            push_policy: None,
            source: None,
        })
        .unwrap();
        // origin already holds the commit: nothing is pushed, even with apply
        assert!(out.push.is_none());
        assert_eq!(out.commit, test.sha);
    }
}
