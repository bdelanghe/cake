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
//! - The remote has one URL, and it is GitHub's `--github-repo` in a plain spelling
//!   (`https://github.com/o/r`, `ssh://git@github.com/o/r` or `git@github.com:o/r`), or the URL
//!   the push goes to; any other is refused, and nothing is sent.
//! - Every read a push stands on is fresh and exact: the repository (a 200 for that name, a
//!   default branch that is a branch name), the base and the head (that branch, a commit, a full
//!   id, read from the place the push goes to, never the clone's remote), and the open pull
//!   requests (the whole `owner:branch` filter percent-encoded). A hub's stale answer is refused.
//! - No `+` anywhere in the head: none goes into a refspec.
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

use crate::push_policy::{Act, Policy};
use crate::wip_push::{github_name, is_github_repo, one_url};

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

/// One request to GitHub. Every read here decides whether something is sent, so a hub's stale
/// fallback is refused (`require_fresh`) and never taken as the answer.
fn send(github: &str, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
    cake_gh::client::Client::ambient(github)
        .require_fresh()
        .send(&cake_gh::Request {
            method: method.into(),
            path,
            body,
            slice: None,
        })
}

/// The commit `branch` is at in the place the push goes to; `None` when that place has no such
/// branch. The place is `target`, the URL the sealed push is sent to, and never the clone's
/// remote: the base, the fast-forward check, "already there" and the read-back after the push are
/// all read from where the push lands. When `target` is GitHub's `gr`, the branch is read from
/// GitHub's API, fresh and held to that branch at a commit's full id
/// (`cake_gh::git_data::branch_commit`). Any other target (a test build's stand-in for GitHub) is
/// asked by git, by that URL itself, and held to the same: one line for that ref, a full id.
fn branch_at(o: &PushOpts, gr: &str, target: &str, branch: &str) -> Result<Option<String>> {
    if is_github_repo(target, gr) {
        let client = cake_gh::client::Client::ambient(o.github).require_fresh();
        return cake_gh::git_data::branch_commit(&client, gr, branch);
    }
    if !cake_gh::git_data::is_branch_name(branch) {
        bail!("`{branch}` is not a branch name; nothing was sent");
    }
    let name = format!("refs/heads/{branch}");
    let out = git_remote(o.repo, &["ls-remote", "--", target, &name])?;
    let mut tip = None;
    for line in out.lines() {
        let Some((id, found)) = line.split_once('\t') else {
            bail!("reading {name} where the push goes answered a line that is no ref ({line:?}); nothing was sent");
        };
        // git matches the name's tail too (`refs/remotes/x/refs/heads/<b>`): only the ref itself
        if found != name {
            continue;
        }
        if tip.is_some() || !cake_core::seal::is_full_id(id) {
            bail!("reading {name} where the push goes did not answer with one full commit id ({line:?}); nothing was sent");
        }
        tip = Some(id.to_string());
    }
    Ok(tip)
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
    // the base is given by its short name too: it is read as `refs/heads/<base>` and sent as the
    // pull request's base, so a full ref name would be checked as one ref and opened on another
    if o.base.starts_with("refs/") {
        bail!(
            "{what}: the base `{}` is a full ref name; give the branch by its short name, so the name cake checks is the name it opens on; nothing was sent",
            o.base
        );
    }
    // no plus goes into a push's refspec, wherever in the name it stands
    if o.head.contains('+') {
        bail!(
            "{what}: `{}` holds a `+`, and no `+` goes into the refspec of a plain push; nothing was sent",
            o.head
        );
    }
    if o.head.starts_with("wip/") {
        bail!(
            "{what}: `{}` is a wip, and a wip is served as slices (cake serve pr); nothing was sent",
            o.head
        );
    }
    let policy = Policy::load(o.push_policy)?;
    let url = one_url(o.repo, o.remote)?;
    let named = github_name(&url);
    // a remote that names another repository than --github-repo is said as that mismatch, not as
    // the other repository's push policy (`--github-repo a/b` run in a clone of c/d). The policy
    // of --github-repo itself is still read first.
    if policy.required_for(&gr).is_none()
        && let Some(n) = named.as_deref()
        && n != gr.to_ascii_lowercase()
    {
        bail!(
            "{} pushes to {n} on GitHub, not to --github-repo {gr}; nothing was sent",
            o.remote
        );
    }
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
    // a rule with an allow list: both verbs push a branch plainly; `pr open` also opens a pull
    // request (checked in `run`)
    crate::push_policy::refuse(
        what,
        &policy,
        &[gr.as_str(), named.as_deref().unwrap_or(gr.as_str())],
        Some(url.as_str()),
        Some(Act::PushBranch),
    )?;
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
    // the push goes to the URL built from --github-repo, never to the remote's, and everything
    // read before and after it is read from that same place (`branch_at`). So the remote must be
    // that place, spelled so that nothing else can be meant: GitHub's --github-repo in one of the
    // three plain spellings (`is_github_repo`: no other host, port, user, helper, escape or
    // query), or the push's URL itself
    let target = cake_core::seal::remote_url(&gr)?;
    if !is_github_repo(&url, &gr) && url != target {
        bail!(
            "{what}: {}'s URL {url:?} is not GitHub's {gr}, where the push would go, in a spelling cake takes (https://github.com/{gr}, ssh://git@github.com/{gr} or git@github.com:{gr}); nothing was sent",
            o.remote
        );
    }
    // fresh, exactly a 200, for exactly this repository, and a default branch that is a branch
    // name: an answer short of that cannot say which branch is the trunk
    let r = cake_gh::client::repository_exact(o.github, &gr)?;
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
    crate::push_policy::refuse(what, &policy, &[full.as_str()], None, Some(Act::PushBranch))?;
    let trunks = cake_core::trunk::trunks(o.repo, o.remote, o.base, &r.default_branch)?;
    cake_core::trunk::refuse(what, o.head, &trunks)?;
    if branch_at(&o, &gr, &target, o.base)?.is_none() {
        bail!("{} has no branch {}; nothing was sent", o.remote, o.base);
    }
    let local = git(
        o.repo,
        &["rev-parse", "--verify", &format!("refs/heads/{}^{{commit}}", o.head)],
    )
    .map_err(|_| anyhow::anyhow!("{what}: no local branch {}; nothing was sent", o.head))?;
    let there = branch_at(&o, &gr, &target, o.head)?;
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
            gr,
            local,
            plain,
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
        // read back from the URL the push went to, as everything before the push was
        let got = branch_at(&o, &gr, &p.target, o.head)?;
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
    // the push half allowed the branch's push; a rule with an allow list must name pr-open too
    let policy = Policy::load(o.push_policy)?;
    crate::push_policy::refuse(
        "pr open",
        &policy,
        &[gr.as_str()],
        None,
        Some(Act::PrOpen),
    )?;
    let owner = gr.split('/').next().unwrap_or_default();
    // the whole `owner:branch` value is percent-encoded: a branch may hold `&`, `#`, `%` or `=`,
    // and none of them may end the filter or start another
    let from = cake_gh::read::enc(&format!("{owner}:{}", o.head));
    let (st, open) = send(
        o.github,
        "GET",
        format!("/repos/{gr}/pulls?state=open&head={from}"),
        Value::Null,
    )?;
    // fail closed: only a fresh 200 that is a list says which pull requests are open. Any other
    // status, a stale answer, and a 200 with anything but a list, is not "none open": nothing is
    // pushed on it
    if st != 200 {
        bail!("reading {gr}'s open pull requests answered {st}: {open}; nothing was sent");
    }
    let Some(list) = open.as_array() else {
        bail!(
            "reading {gr}'s open pull requests answered {st} with no list: {open}; nothing was sent"
        );
    };
    if let Some(p) = list.first() {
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
    // what the push half did, for every error from here on: a branch moved now is not said of a
    // branch that was there already
    let branch = if pushed.push.is_some() {
        "the branch was pushed"
    } else {
        "the branch was already there and was not pushed"
    };
    let (st, made) = send(o.github, "POST", format!("/repos/{gr}/pulls"), pr.clone())
        .with_context(|| format!("opening the pull request got no answer; {branch}, and a pull request may be open"))?;
    // only a 201 that names the pull request is one opened: nothing else is said as "opened"
    if st != 201 {
        bail!(
            "opening the pull request answered {st}: {made}; {branch}, and no pull request is known to be open"
        );
    }
    let Some(n) = made["number"].as_u64().filter(|n| *n > 0) else {
        bail!(
            "opening the pull request answered {st} with no number: {made}; {branch}, and a pull request may be open"
        );
    };
    // the link is this repository's pull request of that number, and nothing else
    let want = format!("https://github.com/{gr}/pull/{n}");
    let link = match made["html_url"].as_str() {
        Some(l) if l.eq_ignore_ascii_case(&want) => l.to_string(),
        _ => bail!(
            "opening the pull request answered {st} for #{n} with a link that is not {want}: {made}; {branch}, and a pull request may be open"
        ),
    };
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
        })
        .unwrap();
        // origin already holds the commit: nothing is pushed, even with apply
        assert!(out.push.is_none());
        assert_eq!(out.commit, test.sha);
    }
}
