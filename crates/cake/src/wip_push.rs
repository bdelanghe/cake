//! `cake stand --push`: push the stood wip, the step `cake stand --apply` leaves to its owner.
//!
//! `cake stand --apply` moves the local wip and keeps origin's old commit on a `backup/wip-*`
//! branch. This pushes that local wip to the remote, and does nothing else. Its rules:
//! - A `wip/*` branch (a pull request's branch that `cake stand --merge` stood has its own rules,
//!   in the paragraph after this list), never a trunk: the arguments come from
//!   [`cake_core::trunk::wip_push_args`], which refuses GitHub's default branch (read now, for
//!   `--github-repo`), the remote's recorded default and main, master and trunk.
//! - Always with a lease: on the full commit id the clone last fetched for the wip
//!   (`refs/remotes/<remote>/<wip>`). Before sending, origin is read again:
//!   when origin holds anything else, it moved, and nothing is sent. The lease holds the same rule
//!   at the moment git sends, so a push made in between is refused by git, not overwritten.
//! - Only over a commit that is kept: some `backup/wip-*` branch must point at origin's commit
//!   (`cake stand --apply` makes it). Nothing is deleted, here or anywhere in cake stand.
//! - A wip origin does not have yet is refused: the first push of a wip is its owner's own.
//! - Never for a repository whose push policy rule requires a signature (policy/push.toml, read by
//!   [`crate::push_policy`]; the rule for owner/repo wins over the owner's). The rule is looked up
//!   for `--github-repo`, for the repository the remote URL names, and for the name GitHub answers
//!   after a rename or transfer: nothing there is pushed without a signature from the rule's
//!   signers, and this step has none. A missing or unreadable policy refuses every push. A URL
//!   on GitHub must name the `--github-repo` repository, and GitHub's `full_name` for it must be
//!   that same name, so the default branch read is the pushed repository's.
//!   The one exception is [`Opts::unattended_wip_push`], which only `cake watch` passes, from an
//!   entry's `unattended_wip_push` declaration, for the push after a stand and re-ice: then the
//!   wip is pushed without a signature only when the wip is literally the declared branch, the declared
//!   branch is a `wip/*` branch and no trunk, GitHub's `full_name` is the declared repository, the
//!   remote's push URL is exactly that repository on github.com ([`is_github_repo`]), and a line
//!   saying so is on disk in the audit file ([`Opts::audit`]) before git sends (docs/signing.md,
//!   "Unattended wip push"). Every other rule here holds for it unchanged.
//! - The remote has one URL: exactly one push URL, the same as the URL it is read from, so the
//!   place the lease was checked is the place the push goes.
//! - One branch and nothing with it: every push carries `--no-recurse-submodules` and
//!   `--no-follow-tags` (from `push_args`), whatever the clone's config says.
//! - A dry run unless `--apply`: it reads, checks everything above, and prints the command.
//!
//! A pull request's branch that `cake stand --merge` stood (any branch that is not `wip/*`) is
//! pushed by the same steps, with one difference: it is pushed only as a fast-forward. Origin's
//! commit (the lease, read as above) must be an ancestor of the local tip, so nothing origin holds
//! is overwritten, and no backup branch is needed or asked for; the output says so. A branch that
//! is not a fast-forward of origin's is refused, nothing sent, and so is one that is not the merge
//! stand cake made of it on the trunk ([`crate::stood::check_merge_stand`], the check signed-serve
//! makes of a stand order: two parents, the first origin's commit, the second in origin's default
//! branch as origin holds it now, and exactly the tree `cake stand --merge` plans). Where
//! the push policy requires a signature, the line to sign is printed only after origin is read now
//! and the push is found to be a fast-forward and that merge stand, on the default branch this
//! clone records for the remote (`refs/remotes/<remote>/HEAD`; a clone
//! with no record gets no line); signed-serve checks it again on GitHub's default branch. With
//! nothing to push, such a branch is "nothing to push" as anywhere else, with nothing to sign. The arguments come from
//! [`cake_core::trunk::stood_push_args`]; the lease, origin read again, the trunk refusal, the one
//! URL, no tags or submodules and the dry run are the wip's rules unchanged. Such a branch is never
//! pushed under `unattended_wip_push`. Where the push policy requires a signature it is refused
//! like a wip, and the refusal prints the line the rule's signer signs for it instead
//! (`cake stand <owner/repo> <branch> <old> <new>`, carried out by `cake signed-serve`,
//! docs/signing.md "Pushing a stood pull request branch in Empathic").

use std::path::Path;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::push_policy::{Policy, Rule};

pub struct Opts<'a> {
    pub repo: &'a Path,
    pub remote: &'a str,
    pub wip: &'a str,
    /// owner/name on GitHub: whose default branch is a trunk
    pub github_repo: &'a str,
    /// `gh`, or a loopback fakehub
    pub github: &'a str,
    /// the plan's trunk, when the caller has a plan: never pushed to either
    pub plan_trunk: Option<&'a str>,
    pub apply: bool,
    /// the branch a `cake watch` entry declares may be pushed without a signature in a repository
    /// whose push policy requires one (`unattended_wip_push`). `None` from `cake stand --push` and
    /// `cake stand --all`, which refuse every such push.
    pub unattended_wip_push: Option<&'a str>,
    /// the push policy's text; `None` is the compiled policy/push.toml (tests pass their own)
    pub push_policy: Option<&'a str>,
    /// the commit the caller checked and means to send (`cake stand --all`: the commit it stood):
    /// refused, nothing sent, when the local wip is anything else
    pub expect_source: Option<&'a str>,
    /// the commit the caller read for origin's wip and means to lease on: refused when origin's
    /// wip, as fetched and as origin says now, is anything else
    pub expect_lease: Option<&'a str>,
    /// under `unattended_wip_push`: the file each unsigned push is appended to, one JSON line
    /// before git sends (refused, nothing sent, when it cannot be written) and one after. Required
    /// for such a push; ignored for every other
    pub audit: Option<&'a Path>,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub wip: String,
    pub remote: String,
    pub github_repo: String,
    /// the commit origin holds for the wip: the lease
    pub origin: String,
    /// the local wip: what is sent
    pub local: String,
    /// the backup branches that keep origin's commit (a wip; empty for a fast-forward)
    pub backups: Vec<String>,
    /// a stood pull request's branch, pushed as a fast-forward: origin's commit stays in its
    /// history, so nothing is overwritten and no backup branch is needed
    pub fast_forward: bool,
    /// `nothing to push`, `would push` (a dry run) or `pushed`
    pub state: String,
    /// the git command, as run or as it would run (empty when nothing is to be sent)
    pub command: String,
    /// true for a push made under `unattended_wip_push`: no signature covers it
    pub unsigned: bool,
    /// the audit line after the push could not be written (the push itself was made)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_error: Option<String>,
    /// the read-back after a push git accepted failed, or found another commit there: the push
    /// was made (the state stays `pushed`), and this says what the read-back saw
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readback_warning: Option<String>,
}

impl Outcome {
    /// Where origin's old commit is kept after the push.
    fn kept(&self) -> String {
        if self.fast_forward {
            "a fast-forward: origin's commit stays in the branch's history, nothing is overwritten, so no backup branch is needed".to_string()
        } else {
            format!("kept on {}", self.backups.join(", "))
        }
    }

    pub fn text(&self) -> String {
        let short = |s: &str| s.chars().take(12).collect::<String>();
        match self.state.as_str() {
            "nothing to push" => format!(
                "{} on {} is already {}: nothing to push\n",
                self.wip,
                self.remote,
                short(&self.local)
            ),
            state => format!(
                "{state}: {} on {} {} -> {} (lease on {}; {})\n  {}\n{}{}",
                self.wip,
                self.remote,
                short(&self.origin),
                short(&self.local),
                short(&self.origin),
                self.kept(),
                self.command,
                if state == "pushed" {
                    ""
                } else {
                    "dry run: nothing was sent; --apply sends it\n"
                },
                self.readback_warning
                    .as_deref()
                    .map(|w| format!("warning: {w}\n"))
                    .unwrap_or_default()
            ),
        }
    }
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

fn commit_of(repo: &Path, r: &str) -> Option<String> {
    git(repo, &["rev-parse", "-q", "--verify", &format!("{r}^{{commit}}")])
        .ok()
        .filter(|s| !s.is_empty())
}

/// A stood pull request's branch moves only forward: `lease` (origin's commit) must be in the
/// history of `local`, so nothing origin holds is overwritten and no backup is needed.
fn forward_only(repo: &Path, remote: &str, wip: &str, lease: &str, local: &str) -> Result<()> {
    if !cake_core::tree::is_ancestor(repo, lease, local) {
        bail!(
            "{wip} is not a wip, and the local {wip} ({local}) is not a fast-forward of {remote}'s ({lease}): a pull request's branch is pushed only forward, and only as cake's merge stand of exactly {remote}'s commit, so nothing origin holds is overwritten. Put the local {wip} back on {remote}'s (on {wip}: git reset --keep {remote}/{wip}; first keep any commit of your own on another branch) and stand it again; nothing was sent"
        );
    }
    Ok(())
}

/// The remote's default branch as this clone records it (`refs/remotes/<remote>/HEAD`, set by a
/// clone or `git remote set-head`), read without asking the remote or GitHub; `None` when the
/// clone has no such record.
fn recorded_default(repo: &Path, remote: &str) -> Option<String> {
    let head = git(repo, &["symbolic-ref", "-q", &format!("refs/remotes/{remote}/HEAD")]).ok()?;
    let branch = head.strip_prefix(&format!("refs/remotes/{remote}/"))?;
    (!branch.is_empty()).then(|| branch.to_string())
}

/// `owner/name` (lowercase) of a GitHub URL (https, ssh, git, or scp-like `git@github.com:o/r`);
/// `None` for anything else, a local path included.
pub fn github_name(url: &str) -> Option<String> {
    let u = url.trim().to_ascii_lowercase();
    let path = if let Some((_, rest)) = u.split_once("://") {
        let (host, path) = rest.split_once('/')?;
        let host = host.rsplit('@').next()?.split(':').next()?;
        (host == "github.com" || host == "www.github.com").then_some(path)?
    } else {
        let (host, path) = u.split_once(':')?;
        (host.rsplit('@').next()? == "github.com").then_some(path)?
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (o, n) = path.split_once('/')?;
    (!o.is_empty() && !n.is_empty() && !n.contains('/')).then(|| format!("{o}/{n}"))
}

/// The one URL `remote` both reads from and pushes to. Refused unless the remote has exactly one
/// push URL and it is the fetch URL: the lease and the check before it read origin through the
/// fetch URL, so a push to any other place (a `pushurl`, or a second one) would go somewhere that
/// was never read.
pub fn one_url(repo: &Path, remote: &str) -> Result<String> {
    let pushes = git(repo, &["remote", "get-url", "--push", "--all", remote])?;
    let fetches = git(repo, &["remote", "get-url", "--all", remote])?;
    let p: Vec<&str> = pushes.lines().filter(|l| !l.trim().is_empty()).collect();
    let f: Vec<&str> = fetches.lines().filter(|l| !l.trim().is_empty()).collect();
    if p.len() != 1 || f.len() != 1 || p[0] != f[0] {
        bail!(
            "{remote} must push to exactly the one URL it is read from, and it pushes to {p:?} while it is read from {f:?}: origin is read before the push and the lease is checked there, so a push anywhere else was never checked; nothing was sent"
        );
    }
    Ok(p[0].to_string())
}

/// Whether `declared` lets `wip` of `gr`, whose push policy requires a signature, be pushed
/// without one: it must be a
/// `wip/*` branch, and literally the wip. (That it is no trunk is checked where every push is, in
/// `wip_push_args`, before anything is sent.)
fn declared_allows(declared: &str, wip: &str, gr: &str) -> Result<()> {
    if !declared.starts_with("wip/") || declared.len() <= "wip/".len() {
        bail!(
            "{gr} declares unattended_wip_push = {declared:?}, which is not a wip/* branch: only a wip is ever pushed without a signature; nothing was sent"
        );
    }
    if declared != wip {
        bail!(
            "{gr} declares unattended_wip_push = {declared:?}, and this entry's wip is {wip:?}: only the declared branch, exactly, is pushed without a signature; nothing was sent"
        );
    }
    Ok(())
}

/// Whether `url` (as git pushes to it, after `insteadOf`) is exactly the GitHub repository `gr`,
/// in one of three spellings and nothing else: `https://github.com/<gr>`,
/// `ssh://git@github.com/<gr>` or `git@github.com:<gr>`, each with or without `.git`, case aside.
/// Unlike [`github_name`] (which reads a name out of any URL that mentions GitHub, to refuse it),
/// this is the allow rule, so anything git could read another way is refused: a remote helper
/// (`<helper>::<url>`), `file://` or any other scheme, a fragment or query (`#`, `?`), userinfo
/// other than ssh's `git@`, a port, `%` escapes, whitespace or a backslash, and a name that is not
/// plain `owner/name`. A local path, another host, an ssh alias or another repository is not it.
pub fn is_github_repo(url: &str, gr: &str) -> bool {
    exact_github_name(url).is_some_and(|n| n == gr.to_ascii_lowercase())
}

#[cfg(test)]
thread_local! {
    /// Tests only, and only in this crate's own unit tests: one push URL (a local origin) taken as
    /// the declared repository on GitHub, so a test can drive a real push under
    /// `unattended_wip_push` end to end. It does not exist in any build but `cargo test`'s.
    static TEST_GITHUB_URL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The unattended push's URL rule: [`is_github_repo`], plus, in unit tests only,
/// `TEST_GITHUB_URL`.
fn pushes_to_declared(url: &str, gr: &str) -> bool {
    #[cfg(test)]
    if TEST_GITHUB_URL.with(|t| t.borrow().as_deref() == Some(url)) {
        return true;
    }
    is_github_repo(url, gr)
}

/// `owner/name` (lowercase) when `url` is spelled exactly as [`is_github_repo`] allows.
pub(crate) fn exact_github_name(url: &str) -> Option<String> {
    if url.contains("::")
        || url
            .chars()
            .any(|c| matches!(c, '#' | '?' | '%' | '\\') || c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let u = url.to_ascii_lowercase();
    let path = ["https://github.com/", "ssh://git@github.com/", "git@github.com:"]
        .iter()
        .find_map(|p| u.strip_prefix(p))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (o, n) = path.split_once('/')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (plain(o) && plain(n)).then(|| format!("{o}/{n}"))
}

/// Seconds since the Unix epoch, now.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Append one JSON line to `file`, creating it and its directory; the line is on disk (synced)
/// when this returns Ok.
pub fn append_line(file: &Path, line: &serde_json::Value) -> Result<()> {
    use std::io::Write;
    if let Some(d) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    // every string of the line redacted: an audit or record line never holds a URL's userinfo
    let line = cake_core::seal::redacted_json(line);
    f.write_all(format!("{line}\n").as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// Refuses a target whose push policy rule requires a signature: the rule for `github_repo`
/// itself, for the repository the remote's URL names on GitHub, or a required rule the URL names
/// anywhere else ([`Policy::required_in_url`]), unless `declared` allows this wip
/// ([`declared_allows`]). A URL that mentions GitHub must name `github_repo`, and one that
/// mentions GitHub but cannot be read as a GitHub repository is refused rather than skipped.
/// For a stood pull request's branch, `signed_order` makes the line the rule's signer signs for
/// exactly this push, after its own checks (an `Err` from it is the refusal instead); when it
/// finds nothing to push (`None`), there is nothing to sign either, and the branch is let through
/// for `run` to say "nothing to push", as it does anywhere else. Returns the repository's name,
/// and the rule that requires a signature, if any (the push is then under the declaration, or has
/// nothing to push).
fn signature_needed(
    policy: &Policy,
    repo: &Path,
    remote: &str,
    github_repo: &str,
    wip: &str,
    declared: Option<&str>,
    signed_order: Option<&dyn Fn() -> Result<Option<String>>>,
) -> Result<(String, Option<Rule>)> {
    let gr = cake_sign::repo_name(github_repo)?;
    let url = one_url(repo, remote)?;
    let named = github_name(&url);
    // a rule with an allow list (policy/push.toml): stand --push pushes with a lease, which is
    // none of its acts, declared or not
    let names = [gr.as_str(), named.as_deref().unwrap_or(gr.as_str())];
    crate::push_policy::refuse("stand --push", policy, &names, Some(url.as_str()), None)?;
    let rule = policy
        .required_for(&gr)
        .or_else(|| named.as_deref().and_then(|n| policy.required_for(n)))
        .or_else(|| policy.required_in_url(&url))
        .cloned();
    if let Some(r) = &rule {
        if let Some(d) = declared {
            declared_allows(d, wip, &gr)?;
        } else {
            let at = if policy.required_for(&gr).is_some() { &gr } else { &url };
            let (rule, who) = (r.describe(), r.who());
            match signed_order {
                // a stood pull request's branch: the one line the signer signs for exactly this
                // push (`None` from it: nothing to push, so nothing to sign; `run` says so and
                // sends nothing)
                Some(line) => {
                    if let Some(line) = line()? {
                        bail!(
                            "{at} matches {rule}: nothing there is pushed without a signature from {who}, and cake stand --push has none. {who} signs this line (cake signed-serve checks it again and acts on only it, in its own clone of the repository: that clone must hold the new commit, so make the stand there, or bring the commit into it, before it is signed):\n  {line}\nnothing was sent"
                        );
                    }
                }
                None => bail!(
                    "{at} matches {rule}: nothing there is pushed without a signature from {who}, and cake stand --push has none. Queue the signed order instead (cake signed-orders --plan-order); nothing was sent"
                ),
            }
        }
    }
    match named {
        Some(n) if n != gr => bail!(
            "{remote} pushes to {n} on GitHub, not to --github-repo {gr}: the trunk would be read for the wrong repository; nothing was sent"
        ),
        None if url.to_ascii_lowercase().contains("github") => bail!(
            "{remote}'s URL {url:?} mentions GitHub but names no repository cake can read, so it cannot be checked against --github-repo {gr}; nothing was sent"
        ),
        _ => {}
    }
    Ok((gr, rule))
}

/// Refuses unless GitHub, asked for `gr` now, answers with that same repository: GitHub follows a
/// renamed or transferred repository's old name, so a name that passed every check above could
/// still land in a repository whose push policy requires a signature, or another one. The
/// answer's `full_name` must be `gr` (case aside) and its rule must not require a signature,
/// unless `declared` (the push is under an entry's `unattended_wip_push`), when it must be exactly
/// the declared repository `gr`. Returns the default branch GitHub gave.
fn github_says(policy: &Policy, github: &str, gr: &str, declared: bool) -> Result<String> {
    let r = cake_gh::client::repository(github, gr)?;
    let Some(full) = r.full_name.map(|n| n.to_ascii_lowercase()) else {
        bail!(
            "GitHub did not say which repository {gr} is (no full_name), so a rename or transfer cannot be ruled out; nothing was sent"
        );
    };
    if let Some(rule) = policy.required_for(&full)
        && !declared
    {
        bail!(
            "GitHub answers {gr} with {full}, which matches {} (renamed or transferred): nothing there is pushed without a signature from {}, and cake stand --push has none; nothing was sent",
            rule.describe(),
            rule.who()
        );
    }
    if full != gr.to_ascii_lowercase() {
        bail!(
            "GitHub answers {gr} with {full}: the repository was renamed or transferred, so the push would land somewhere --github-repo does not name. Point the remote and --github-repo at {full}; nothing was sent"
        );
    }
    crate::push_policy::refuse("stand --push", policy, &[full.as_str()], None, None)?;
    Ok(r.default_branch)
}

/// Push the stood wip (see the module docs): every check first, then, with `apply`, the one
/// leased push, then origin read back.
pub fn run(o: &Opts) -> Result<Outcome> {
    let (repo, remote, wip) = (o.repo, o.remote, o.wip);
    if remote.is_empty() || remote.starts_with('-') || remote.contains(char::is_whitespace) {
        bail!("`{remote}` is not a remote's name; nothing was sent");
    }
    if git(repo, &["check-ref-format", &format!("refs/heads/{wip}")]).is_err()
        || wip.starts_with('-')
    {
        bail!("`{wip}` is not a branch name; nothing was sent");
    }
    // a wip keeps its own rules; any other branch is a pull request's that `cake stand --merge`
    // stood, pushed only as a fast-forward
    // which repositories need a signature: unreadable, nothing is pushed anywhere
    let policy = Policy::load(o.push_policy)?;
    let is_wip = wip.starts_with("wip/");
    if !is_wip && o.unattended_wip_push.is_some() {
        bail!(
            "`{wip}` is not a wip branch (wip/*), and only a wip is ever pushed without a signature; nothing was sent"
        );
    }
    if !is_wip {
        // main, master, trunk and the plan's trunk, said before anything is read; GitHub's
        // default branch is refused below, where every push is
        let plan: Vec<&str> = o.plan_trunk.into_iter().collect();
        cake_core::trunk::refuse("stand --push", wip, &plan)?;
    }
    // for a stood pull request's branch where the push policy requires a signature: the line the
    // rule's signer signs for this exact push,
    // printed only after origin is read now and the push is found to be a real fast-forward and
    // the merge stand signed-serve checks for (`None`: nothing to push, so nothing to sign)
    let refs = crate::remote_refs::RemoteRefs::new(remote, o.github, |args| git_remote(repo, args));
    let signed_order: &dyn Fn() -> Result<Option<String>> = &|| {
        let Some(new) = commit_of(repo, &format!("refs/heads/{wip}")) else {
            bail!("there is no local branch {wip}; nothing was sent");
        };
        let Some(old) = commit_of(repo, &format!("refs/remotes/{remote}/{wip}")) else {
            bail!(
                "{remote} has no {wip} as this clone last fetched it: the first push of a branch is its owner's own; nothing was sent"
            );
        };
        let now = refs.branch(wip)?;
        if now.as_deref() != Some(old.as_str()) {
            bail!(
                "{remote} moved: it holds {} for {wip}, and this clone last saw {old}. Fetch, run cake stand again, then push; nothing was sent",
                now.as_deref().unwrap_or("no branch")
            );
        }
        if new == old {
            return Ok(None);
        }
        forward_only(repo, remote, wip, &old, &new)?;
        // the merge-stand check signed-serve makes, on the trunk this clone records for the
        // remote, so a line signed-serve would refuse is never printed to be signed
        let Some(default) = recorded_default(repo, remote) else {
            bail!(
                "this clone does not record {remote}'s default branch (refs/remotes/{remote}/HEAD), so {wip} cannot be checked as the merge stand signed-serve requires, and no line is printed for Bobby to sign. Record it (git remote set-head {remote} --auto) and run this again; nothing was sent"
            );
        };
        crate::stood::check_merge_stand(repo, &refs, &default, wip, &old, &new)?;
        // the repository named only when --github-repo itself is the one whose rule the line is for
        Ok(Some(match cake_sign::repo_name(o.github_repo) {
            Ok(gr) if policy.required_for(&gr).is_some() => {
                format!("cake stand {gr} {wip} {old} {new}")
            }
            _ => format!("cake stand <owner/repo> {wip} {old} {new}"),
        }))
    };
    let (gr, signed) = signature_needed(
        &policy,
        repo,
        remote,
        o.github_repo,
        wip,
        o.unattended_wip_push.filter(|_| is_wip),
        (!is_wip).then_some(signed_order),
    )?;
    // past `signature_needed`, a push that needs a signature is one under the declaration
    let declared = signed.is_some() && is_wip && o.unattended_wip_push.is_some();
    let Some(local) = commit_of(repo, &format!("refs/heads/{wip}")) else {
        bail!("there is no local branch {wip}; nothing was sent");
    };
    let Some(lease) = commit_of(repo, &format!("refs/remotes/{remote}/{wip}")) else {
        bail!(
            "{remote} has no {wip} as this clone last fetched it: the first push of a {} is its owner's own (git push -u {remote} {wip}); nothing was sent",
            if is_wip { "wip" } else { "branch" }
        );
    };
    if let Some(s) = o.expect_source
        && s != local
    {
        bail!(
            "the local {wip} is {local}, not {s}, the commit that was stood and checked: something moved it since; nothing was sent"
        );
    }
    if let Some(l) = o.expect_lease
        && l != lease
    {
        bail!(
            "{remote}'s {wip} was {l} when this run read it and is {lease} now: {remote} moved, so the stand is not over what {remote} holds; nothing was sent"
        );
    }
    let now = refs.branch(wip)?;
    if now.as_deref() != Some(lease.as_str()) {
        bail!(
            "{remote} moved: it holds {} for {wip}, and this clone last saw {lease}. Fetch, run cake stand again, then push; nothing was sent",
            now.as_deref().unwrap_or("no branch")
        );
    }
    let mut out = Outcome {
        wip: wip.to_string(),
        remote: remote.to_string(),
        github_repo: gr.clone(),
        origin: lease.clone(),
        local: local.clone(),
        backups: vec![],
        fast_forward: !is_wip,
        state: "nothing to push".into(),
        command: String::new(),
        unsigned: false,
        audit_error: None,
        readback_warning: None,
    };
    if local == lease {
        return Ok(out);
    }
    // past here a push that needs a signature is only one under the declaration:
    // `signature_needed` lets any other such branch through only when there was nothing to push,
    // returned just above
    if let Some(r) = &signed
        && !declared
    {
        bail!(
            "the repository matches {}: nothing there is pushed without a signature from {}, and the local {wip} moved since it was found to have nothing to push; nothing was sent",
            r.describe(),
            r.who()
        );
    }
    if !is_wip {
        forward_only(repo, remote, wip, &lease, &local)?;
    } else {
        out.backups = git(
            repo,
            &[
                "for-each-ref",
                "--points-at",
                &lease,
                "--format=%(refname:short)",
                "refs/heads/backup/",
            ],
        )?
        .lines()
        .filter(|l| l.starts_with("backup/wip-"))
        .map(String::from)
        .collect();
        if out.backups.is_empty() {
            bail!(
                "{remote}'s {wip} ({lease}) is kept on no backup/wip-* branch, so the push would leave it nowhere: run cake stand --apply first, which keeps it; nothing was sent"
            );
        }
    }
    // the trunk as GitHub names it now, for the repository GitHub says it is: unread, nothing is
    // sent; a plan's own trunk, when the caller knows one, is a trunk too
    let default = github_says(&policy, o.github, &gr, declared)?;
    let plan_trunk = o.plan_trunk.filter(|t| !t.is_empty()).unwrap_or(default.as_str());
    let trunks = cake_core::trunk::trunks(repo, remote, plan_trunk, &default)?;
    if !is_wip {
        // a branch that is not a wip is pushed only as the merge stand cake made of it on the
        // trunk, the same check signed-serve makes of a stand order
        crate::stood::check_merge_stand(repo, &refs, &default, wip, &lease, &local)?;
    }
    let push = cake_core::trunk::Push {
        remote,
        branch: wip,
        lease: &lease,
        source: &local,
    };
    let args = if is_wip {
        cake_core::trunk::wip_push_args("stand --push", &push, &trunks)?
    } else {
        cake_core::trunk::stood_push_args("stand --push", &push, &trunks)?
    };
    out.command = format!("git {}", args.join(" "));
    // under the declaration, the push goes to exactly the declared repository on GitHub, and is
    // written down before it is made
    let audit = if declared {
        let url = one_url(repo, remote)?;
        if !pushes_to_declared(&url, &gr) {
            bail!(
                "{gr} declares unattended_wip_push, and {remote} pushes to {url:?}, which is not github.com/{gr}: a push without a signature goes only to the declared repository on GitHub; nothing was sent"
            );
        }
        let Some(file) = o.audit else {
            bail!(
                "{gr} declares unattended_wip_push, and this run has no audit file to record a push without a signature in; nothing was sent"
            );
        };
        Some(file)
    } else {
        None
    };
    if !o.apply {
        out.state = "would push".into();
        return Ok(out);
    }
    let line = |phase: &str, result: Option<&str>| {
        serde_json::json!({
            "time": now_secs(), "repo": gr, "branch": wip, "old": lease, "new": local,
            "unsigned": true, "phase": phase, "result": result,
        })
    };
    if let Some(file) = audit
        && let Err(e) = append_line(file, &line("attempt", None))
    {
        bail!(
            "the push of {wip} without a signature could not be recorded in {} ({e:#}), so it is not made; nothing was sent",
            file.display()
        );
    }
    // where origin's old commit stays, whatever happens next
    let kept_old = if is_wip {
        format!("{lease} is kept on {}", out.backups.join(", "))
    } else {
        format!("{lease} is in the history of {local} (a fast-forward)")
    };
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    // set when git reported an error and the remote holds the pushed commit all the same
    let mut made_despite: Option<String> = None;
    if let Err(e) = git_remote(repo, &a) {
        // An error from git is not proof that nothing was sent: the connection can drop after the
        // remote took the push and before git heard so. The remote itself says which it was.
        match refs.branch(wip) {
            Ok(Some(c)) if c == local => made_despite = Some(format!("{e}")),
            // the commit it had, another one, or no branch: it does not hold what was sent, so
            // the push was refused (a lease that no longer held is another pusher's commit there)
            Ok(_) => {
                if let Some(file) = audit {
                    let _ = append_line(file, &line("result", Some(&format!("refused: {e}"))));
                }
                // git's own words; why it refused (a lease, a hook, a protected branch, the
                // network) is for them to say, not for cake to guess
                bail!("{remote} did not accept the push of {wip}. git said: {e}\n{kept_old}");
            }
            Err(r) => {
                // no answer from the remote: not known, and said so
                let holds = format!("{remote}'s {wip} could not be read to tell ({r:#})");
                if let Some(file) = audit {
                    let _ = append_line(file, &line("result", Some(&format!("unconfirmed: {e}; {holds}"))));
                }
                bail!(
                    "git reported an error pushing {wip}, and {holds}: whether the push was made is not known. git said: {e}\n{kept_old}"
                );
            }
        }
    }
    out.unsigned = declared;
    if let Some(file) = audit
        && let Err(e) = append_line(file, &line("result", Some("pushed")))
    {
        out.audit_error = Some(format!("the push was made, and its result line was not written to {}: {e:#}", file.display()));
    }
    // git accepted the push, so it was made: from here on nothing reports it as refused. The
    // read-back only adds a warning when it cannot confirm it (a network blip, a rate limit, or a
    // second pusher that moved the branch since)
    out.state = "pushed".into();
    if let Some(e) = made_despite {
        // the remote was just read and holds the pushed commit: no second read-back
        out.readback_warning = Some(format!(
            "git reported an error, and {remote} holds the pushed {local} for {wip}, so the push was made. git said: {e}; {kept_old}"
        ));
        return Ok(out);
    }
    match refs.branch(wip) {
        Ok(after) if after.as_deref() == Some(local.as_str()) => {}
        Ok(after) => {
            out.readback_warning = Some(format!(
                "git accepted the push, and {remote} now holds {} for {wip}, not the pushed {local}: something moved it since; {kept_old}",
                after.as_deref().unwrap_or("no branch"),
            ))
        }
        Err(e) => {
            out.readback_warning = Some(format!(
                "git accepted the push, and {remote}'s {wip} could not be read back to confirm it ({e:#}); {kept_old}"
            ))
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{Opts, Outcome, TEST_GITHUB_URL, append_line, declared_allows, github_name, is_github_repo, run};
    use std::path::Path;

    /// The three ways past a scheme-blind reading, and their kin: a remote helper, another
    /// scheme, a fragment or query, userinfo, a port. Each names empathic/r somewhere, and none is
    /// it.
    #[test]
    fn a_url_that_only_looks_like_the_declared_repository_is_refused() {
        for url in [
            "foo::https://github.com/empathic/r",
            "ext::ssh git@github.com:empathic/r",
            "file://github.com/empathic/r",
            "git://github.com/empathic/r",
            "http://github.com/empathic/r",
            "https://evil.com#@github.com/empathic/r",
            "https://evil.com?@github.com/empathic/r",
            "https://github.com/empathic/r?x=1",
            "https://github.com/empathic/r#x",
            "https://user@github.com/empathic/r",
            "https://github.com@evil.com/empathic/r",
            "https://github.com:443/empathic/r",
            "ssh://git@github.com:22/empathic/r",
            "ssh://evil@github.com/empathic/r",
            "ssh://github.com/empathic/r",
            "evil@github.com:empathic/r",
            "https://github.com/empathic/%72",
            "https://github.com/empathic/r/",
            "https://github.com/empathic/../empathic/r",
            " https://github.com/empathic/r",
        ] {
            assert!(!is_github_repo(url, "empathic/r"), "{url}");
        }
    }

    #[test]
    fn wip_lease_uses_rest() {
        use crate::remote_refs::tests::{Fixture, REPO};

        let test = Fixture::new(|fake, sha| {
            fake.set_ref(REPO, "refs/heads/wip/topic", sha);
        });
        test.git(&["branch", "wip/topic"]);
        test.git(&["update-ref", "refs/remotes/origin/wip/topic", &test.sha]);
        let out = run(&Opts {
            repo: test.path(),
            remote: "origin",
            wip: "wip/topic",
            github_repo: REPO,
            github: &test.github,
            plan_trunk: None,
            apply: false,
            unattended_wip_push: None,
            push_policy: None,
            expect_source: None,
            expect_lease: None,
            audit: None,
        })
        .unwrap();
        assert_eq!(out.origin, test.sha);
        assert_eq!(out.state, "nothing to push");
    }

    fn g(d: &Path, a: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(d)
            .args(a)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@example.com"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@example.com"),
            ])
            .output()
            .unwrap();
        assert!(o.status.success(), "{a:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A loopback fakehub that answers one repository read: `full_name` and `main` as default.
    fn fakehub(full_name: &'static str) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut req = vec![];
            let mut b = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut b).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&b[..n]);
            }
            let body = format!(r#"{{"default_branch":"main","full_name":"{full_name}"}}"#);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        format!("http://127.0.0.1:{port}")
    }

    /// A local origin with `wip/x` pushed, a clone whose `wip/x` is one commit past it (the stand),
    /// and origin's commit kept on a backup branch: (temp root, origin, clone, lease, local).
    fn stood_wip() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf, String, String) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let origin = root.join("origin.git");
        let work = root.join("work");
        g(root, &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
        g(root, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
        g(&work, &["remote", "add", "origin", origin.to_str().unwrap()]);
        std::fs::write(work.join("a.txt"), "a\n").unwrap();
        g(&work, &["add", "a.txt"]);
        g(&work, &["commit", "-q", "-m", "base"]);
        g(&work, &["checkout", "-q", "-b", "wip/x"]);
        std::fs::write(work.join("a.txt"), "a\nwip\n").unwrap();
        g(&work, &["commit", "-q", "-am", "wip"]);
        // origin takes both branches by fetching from the clone, so this fixture writes no push
        // (the trunk guard's tripwire allows a push nowhere outside trunk.rs)
        g(&origin, &["fetch", "-q", work.to_str().unwrap(), "main:main", "wip/x:wip/x"]);
        g(&work, &["fetch", "-q", "origin"]);
        g(&work, &["branch", "-q", "--set-upstream-to=origin/wip/x", "wip/x"]);
        let lease = g(&work, &["rev-parse", "wip/x"]);
        g(&work, &["branch", "backup/wip-test", &lease]);
        std::fs::write(work.join("a.txt"), "a\nwip\nstood\n").unwrap();
        g(&work, &["commit", "-q", "-am", "stood"]);
        let local = g(&work, &["rev-parse", "wip/x"]);
        (t, origin, work, lease, local)
    }

    /// A real push under `unattended_wip_push`, end to end, to a local origin taken as the
    /// declared repository through the test-only `TEST_GITHUB_URL`: the attempt line is on disk
    /// before git sends (a pre-push hook copies the audit file at that moment), the result line is
    /// after it, origin holds the new commit, and the outcome says `unsigned`.
    #[test]
    fn an_unattended_push_is_written_down_before_and_after_and_marked_unsigned() {
        let (t, origin, work, lease, local) = stood_wip();
        let root = t.path();
        // the moment git is about to send: what the audit file holds then
        let audit = root.join("state/unattended-wip-push.jsonl");
        let seen = root.join("seen-at-push.jsonl");
        let hooks = root.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("pre-push");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ncat > /dev/null\ncp '{}' '{}'\n", audit.display(), seen.display()),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        g(&work, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        TEST_GITHUB_URL.with(|u| *u.borrow_mut() = Some(origin.to_str().unwrap().to_string()));
        let github = fakehub("empathic/r");
        let out = run(&Opts {
            repo: &work,
            remote: "origin",
            wip: "wip/x",
            github_repo: "empathic/r",
            github: &github,
            plan_trunk: Some("main"),
            apply: true,
            unattended_wip_push: Some("wip/x"),
            expect_source: Some(&local),
            expect_lease: Some(&lease),
            audit: Some(&audit),
            push_policy: None,
        })
        .unwrap();
        assert_eq!(out.state, "pushed");
        assert!(out.unsigned, "a push no signature covers says so");
        assert!(out.audit_error.is_none(), "{:?}", out.audit_error);
        assert_eq!(g(&origin, &["rev-parse", "refs/heads/wip/x"]), local, "origin holds the stood commit");
        let lines = |p: &Path| -> Vec<serde_json::Value> {
            std::fs::read_to_string(p)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        // before git sent: the attempt line, and only it
        let before = lines(&seen);
        assert_eq!(before.len(), 1, "{before:?}");
        assert_eq!(before[0]["phase"], "attempt");
        assert_eq!(before[0]["result"], serde_json::Value::Null);
        // after: the attempt, then the result
        let after = lines(&audit);
        assert_eq!(after.len(), 2, "{after:?}");
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1]["phase"], "result");
        assert_eq!(after[1]["result"], "pushed");
        for l in &after {
            assert_eq!(l["unsigned"], true);
            assert_eq!(l["repo"], "empathic/r");
            assert_eq!(l["branch"], "wip/x");
            assert_eq!(l["old"], lease.as_str());
            assert_eq!(l["new"], local.as_str());
        }
    }

    /// An unattended push to the stood wip where origin, once git has accepted the push, either
    /// cannot be read (`fail_readback`: its upload-pack exits 1 from then on) or holds another
    /// commit (a post-receive hook moves the branch back): returns the outcome and the commit
    /// origin's wip/x holds at the end.
    fn push_then_origin(fail_readback: bool) -> (Outcome, String, String, String) {
        use std::os::unix::fs::PermissionsExt;
        let (t, origin, work, lease, local) = stood_wip();
        let root = t.path();
        let exec = |p: &Path, body: String| {
            std::fs::write(p, body).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let marker = root.join("pushed");
        if fail_readback {
            // origin is readable until git has accepted the push, and not after
            exec(&origin.join("hooks/post-receive"), format!("#!/bin/sh\ncat > /dev/null\ntouch '{}'\n", marker.display()));
            let up = root.join("upload-pack");
            exec(
                &up,
                format!("#!/bin/sh\nif [ -e '{}' ]; then echo 'read refused' >&2; exit 1; fi\nexec git-upload-pack \"$@\"\n", marker.display()),
            );
            g(&work, &["config", "remote.origin.uploadpack", up.to_str().unwrap()]);
        } else {
            // a second pusher moves the branch back the moment the push lands
            exec(
                &origin.join("hooks/post-receive"),
                format!("#!/bin/sh\ncat > /dev/null\ngit update-ref refs/heads/wip/x {lease}\n"),
            );
        }
        TEST_GITHUB_URL.with(|u| *u.borrow_mut() = Some(origin.to_str().unwrap().to_string()));
        let github = fakehub("empathic/r");
        let audit = root.join("audit.jsonl");
        let out = run(&Opts {
            repo: &work,
            remote: "origin",
            wip: "wip/x",
            github_repo: "empathic/r",
            github: &github,
            plan_trunk: Some("main"),
            apply: true,
            unattended_wip_push: Some("wip/x"),
            expect_source: Some(&local),
            expect_lease: Some(&lease),
            audit: Some(&audit),
            push_policy: None,
        })
        .expect("a push git accepted is never an error");
        let now = g(&origin, &["rev-parse", "refs/heads/wip/x"]);
        (out, now, lease, local)
    }

    /// Once git accepts the push it was made: a read-back that fails afterwards (a network blip, a
    /// rate limit) is a warning on a `pushed` outcome, never a refusal, and the push stays marked
    /// unsigned.
    #[test]
    fn a_read_back_that_fails_after_the_push_leaves_it_pushed_with_a_warning() {
        let (out, now, _, local) = push_then_origin(true);
        assert_eq!(now, local, "the push was made");
        assert_eq!(out.state, "pushed");
        assert!(out.unsigned, "a declared push stays marked unsigned");
        let w = out.readback_warning.as_deref().expect("a warning");
        assert!(w.contains("could not be read back"), "{w}");
        assert!(out.text().contains("warning: git accepted the push"), "{}", out.text());
    }

    /// A read-back that finds another commit (someone moved the branch since) says so, on a
    /// `pushed` outcome.
    #[test]
    fn a_read_back_that_finds_another_commit_leaves_it_pushed_with_a_warning() {
        let (out, now, lease, local) = push_then_origin(false);
        assert_eq!(now, lease, "the hook moved it back");
        assert_eq!(out.state, "pushed");
        assert!(out.unsigned);
        let w = out.readback_warning.as_deref().expect("a warning");
        assert!(w.contains(&format!("now holds {lease}")) && w.contains(&format!("not the pushed {local}")), "{w}");
    }

    /// An unattended push of the stood wip where git itself reports an error. Origin's
    /// receive-pack is a stand-in that exits 1: after really taking the push (`takes`), or without
    /// taking it; with `unreadable`, origin cannot be read once the stand-in has run. Returns what
    /// `run` gave, the last audit line's `result`, the commit origin's wip/x holds at the end, and
    /// (lease, local).
    fn push_that_errors(takes: bool, unreadable: bool) -> (anyhow::Result<Outcome>, String, String, String, String) {
        use std::os::unix::fs::PermissionsExt;
        let (t, origin, work, lease, local) = stood_wip();
        let root = t.path();
        let exec = |p: &Path, body: String| {
            std::fs::write(p, body).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let marker = root.join("ran");
        let receive = root.join("receive-pack");
        exec(
            &receive,
            format!(
                "#!/bin/sh\n{}touch '{}'\nexit 1\n",
                if takes { "git-receive-pack \"$@\"\n" } else { "" },
                marker.display()
            ),
        );
        g(&work, &["config", "remote.origin.receivepack", receive.to_str().unwrap()]);
        if unreadable {
            let up = root.join("upload-pack");
            exec(
                &up,
                format!("#!/bin/sh\nif [ -e '{}' ]; then echo 'read refused' >&2; exit 1; fi\nexec git-upload-pack \"$@\"\n", marker.display()),
            );
            g(&work, &["config", "remote.origin.uploadpack", up.to_str().unwrap()]);
        }
        TEST_GITHUB_URL.with(|u| *u.borrow_mut() = Some(origin.to_str().unwrap().to_string()));
        let github = fakehub("empathic/r");
        let audit = root.join("audit.jsonl");
        let out = run(&Opts {
            repo: &work,
            remote: "origin",
            wip: "wip/x",
            github_repo: "empathic/r",
            github: &github,
            plan_trunk: Some("main"),
            apply: true,
            unattended_wip_push: Some("wip/x"),
            expect_source: Some(&local),
            expect_lease: Some(&lease),
            audit: Some(&audit),
            push_policy: None,
        });
        let last: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&audit).unwrap().lines().last().unwrap()).unwrap();
        let result = last["result"].as_str().unwrap_or_default().to_string();
        let now = g(&origin, &["rev-parse", "refs/heads/wip/x"]);
        (out, result, now, lease, local)
    }

    /// git can report an error after origin took the push (the connection dropped before git heard
    /// so). Origin holds the pushed commit, so the push was made: `pushed`, marked unsigned, the
    /// audit line says `pushed`, and a warning carries what git said. Never a refusal.
    #[test]
    fn a_push_git_reports_as_failed_that_origin_took_is_pushed_with_a_warning() {
        let (out, result, now, _, local) = push_that_errors(true, false);
        assert_eq!(now, local, "origin took the push");
        let out = out.expect("a push origin holds is not an error");
        assert_eq!(out.state, "pushed");
        assert!(out.unsigned, "a declared push stays marked unsigned");
        assert_eq!(result, "pushed");
        let w = out.readback_warning.as_deref().expect("a warning");
        assert!(w.contains("git reported an error") && w.contains("the push was made"), "{w}");
    }

    /// git reports an error and origin still holds the commit it had: the push was refused, and
    /// the audit line says so.
    #[test]
    fn a_push_git_reports_as_failed_that_origin_did_not_take_is_refused() {
        let (out, result, now, lease, _) = push_that_errors(false, false);
        assert_eq!(now, lease, "origin is as it was");
        let e = format!("{:#}", out.unwrap_err());
        assert!(e.contains("did not accept the push"), "{e}");
        assert!(result.starts_with("refused: "), "{result}");
    }

    /// git reports an error and origin cannot be read to tell: neither `pushed` nor `refused` is
    /// claimed. The error and the audit line both say it is not known.
    #[test]
    fn a_push_git_reports_as_failed_with_origin_unreadable_is_recorded_as_unconfirmed() {
        let (out, result, _, _, _) = push_that_errors(true, true);
        let e = format!("{:#}", out.unwrap_err());
        assert!(e.contains("whether the push was made is not known"), "{e}");
        assert!(result.starts_with("unconfirmed: "), "{result}");
    }

    /// Without the test-only URL, the same local origin is refused before anything is written or
    /// sent: the seam is the only way past the URL rule.
    #[test]
    fn without_the_test_url_a_local_origin_takes_no_unattended_push() {
        let (t, origin, work, lease, _) = stood_wip();
        let audit = t.path().join("audit.jsonl");
        let github = fakehub("empathic/r");
        let e = run(&Opts {
            repo: &work,
            remote: "origin",
            wip: "wip/x",
            github_repo: "empathic/r",
            github: &github,
            plan_trunk: Some("main"),
            apply: true,
            unattended_wip_push: Some("wip/x"),
            expect_source: None,
            expect_lease: None,
            audit: Some(&audit),
            push_policy: None,
        })
        .unwrap_err()
        .to_string();
        assert!(e.contains("not github.com/empathic/r"), "{e}");
        assert!(!audit.exists(), "nothing written");
        assert_eq!(g(&origin, &["rev-parse", "refs/heads/wip/x"]), lease, "nothing sent");
    }

    /// A branch that is not a wip is never pushed under `unattended_wip_push`, even when the
    /// declaration names it: refused before anything is read or sent.
    #[test]
    fn a_branch_that_is_not_a_wip_is_never_pushed_unattended() {
        let (t, origin, work, lease, _) = stood_wip();
        g(&work, &["branch", "pr/x", "wip/x"]);
        let audit = t.path().join("audit.jsonl");
        let e = run(&Opts {
            repo: &work,
            remote: "origin",
            wip: "pr/x",
            github_repo: "empathic/r",
            // never asked: the refusal comes first
            github: "http://127.0.0.1:9",
            plan_trunk: Some("main"),
            apply: true,
            unattended_wip_push: Some("pr/x"),
            expect_source: None,
            expect_lease: None,
            audit: Some(&audit),
            push_policy: None,
        })
        .unwrap_err()
        .to_string();
        assert!(e.contains("not a wip branch"), "{e}");
        assert!(e.contains("nothing was sent"), "{e}");
        assert!(!audit.exists(), "nothing written");
        assert_eq!(g(&origin, &["rev-parse", "refs/heads/wip/x"]), lease, "nothing sent");
        assert!(g(&origin, &["for-each-ref", "refs/heads/pr/"]).is_empty(), "nothing sent");
    }

    /// A stand --push by hand (no declaration) of the stood wip to `github_repo` under `policy`:
    /// a dry run unless `apply`. GitHub, if asked, answers `full_name`.
    fn push_under(policy: &str, github_repo: &str, full_name: &'static str, apply: bool) -> (anyhow::Result<Outcome>, std::path::PathBuf, String) {
        let (t, origin, work, lease, _) = stood_wip();
        let github = fakehub(full_name);
        let r = run(&Opts {
            repo: &work,
            remote: "origin",
            wip: "wip/x",
            github_repo,
            github: &github,
            plan_trunk: Some("main"),
            apply,
            unattended_wip_push: None,
            expect_source: None,
            expect_lease: None,
            audit: None,
            push_policy: Some(policy),
        });
        // keep the temp root alive until origin is read
        let now = g(&origin, &["rev-parse", "refs/heads/wip/x"]);
        assert_eq!(now, lease, "nothing sent");
        drop(t);
        (r, origin, now)
    }

    /// The policy is not about Empathic: any owner it names requires the signature, and the
    /// refusal names the rule.
    #[test]
    fn an_owner_the_policy_names_requires_a_signature_whoever_it_is() {
        let policy = "[[rule]]\nmatch = \"acme\"\nsignature = \"required\"\nsigners = [\"bobby\"]\n";
        let (r, _, _) = push_under(policy, "acme/r", "acme/r", true);
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("push policy rule \"acme\""), "{e}");
        assert!(e.contains("signature from bobby"), "{e}");
        assert!(e.contains("nothing was sent"), "{e}");
    }

    /// A repository rule overrides its owner's: `empathic/r` set to none is pushed without a
    /// signature while the rest of `empathic` still requires one.
    #[test]
    fn a_repository_set_to_none_overrides_its_owners_rule() {
        let policy = "[[rule]]\nmatch = \"empathic\"\nsignature = \"required\"\nsigners = [\"bobby\"]\n\n\
                      [[rule]]\nmatch = \"empathic/r\"\nsignature = \"none\"\n";
        let (r, _, _) = push_under(policy, "empathic/r", "empathic/r", false);
        assert_eq!(r.unwrap().state, "would push");
        let (r, _, _) = push_under(policy, "empathic/other", "empathic/other", false);
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("push policy rule \"empathic\""), "{e}");
    }

    /// A policy cake cannot read refuses every push: fail closed, nothing sent.
    #[test]
    fn an_unreadable_policy_refuses_the_push() {
        let (r, _, _) = push_under("not toml [[", "someone/r", "someone/r", true);
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("policy/push.toml"), "{e}");
    }

    /// Under `unattended_wip_push` the push URL must be the declared repository on github.com:
    /// https or ssh, `.git` or not, any case. A local path, another host, an ssh alias, another
    /// owner or repository is refused.
    #[test]
    fn only_the_declared_repository_on_github_takes_an_unsigned_push() {
        for url in [
            "https://github.com/empathic/r",
            "https://github.com/Empathic/R.git",
            "git@github.com:empathic/r.git",
            "ssh://git@github.com/empathic/r",
        ] {
            assert!(is_github_repo(url, "empathic/r"), "{url}");
        }
        for url in [
            "/tmp/origin.git",
            "file:///tmp/empathic/r.git",
            "https://example.com/empathic/r.git",
            "github-work:empathic/r.git",
            "git@github.com:empathic/other.git",
            "git@github.com:someone/r.git",
            "https://github.com/empathic/r/extra",
        ] {
            assert!(!is_github_repo(url, "empathic/r"), "{url}");
        }
    }

    /// The declaration must be a `wip/*` branch and exactly the entry's wip; each is its own
    /// reason.
    #[test]
    fn a_declaration_is_a_wip_branch_and_exactly_the_entrys_wip() {
        let not_wip = declared_allows("main", "wip/x", "empathic/r").unwrap_err().to_string();
        assert!(not_wip.contains("not a wip/* branch"), "{not_wip}");
        let bare = declared_allows("wip/", "wip/", "empathic/r").unwrap_err().to_string();
        assert!(bare.contains("not a wip/* branch"), "{bare}");
        let other = declared_allows("wip/other", "wip/x", "empathic/r").unwrap_err().to_string();
        assert!(other.contains("only the declared branch"), "{other}");
        declared_allows("wip/x", "wip/x", "empathic/r").unwrap();
    }

    /// The audit file: lines are appended, its directory made; a file that cannot be written is an
    /// error (the push is then not made).
    #[test]
    fn the_audit_file_takes_one_line_per_call_and_says_when_it_cannot() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("state/unattended-wip-push.jsonl");
        append_line(&f, &serde_json::json!({"phase": "attempt"})).unwrap();
        append_line(&f, &serde_json::json!({"phase": "result"})).unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["phase"], "attempt");
        assert_eq!(lines[1]["phase"], "result");
        // a directory where the file should be: not writable as a file
        let blocked = d.path().join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(append_line(&blocked, &serde_json::json!({})).is_err());
    }

    #[test]
    fn a_github_url_names_its_repository_and_nothing_else_does() {
        for (url, want) in [
            ("https://github.com/O/R.git", Some("o/r")),
            ("https://x-access-token@github.com/o/r", Some("o/r")),
            ("git@github.com:empathic/r.git", Some("empathic/r")),
            ("ssh://git@github.com:22/o/r.git", Some("o/r")),
            ("/tmp/origin.git", None),
            ("https://example.com/o/r.git", None),
            ("git@example.com:o/r.git", None),
            ("https://github.com/o/r/extra", None),
        ] {
            assert_eq!(github_name(url).as_deref(), want, "{url}");
        }
    }
}
