//! `cake stand --push`: push the stood wip, the step `cake stand --apply` leaves to its owner.
//!
//! `cake stand --apply` moves the local wip and keeps origin's old commit on a `backup/wip-*`
//! branch. This pushes that local wip to the remote, and does nothing else. Its rules:
//! - Only a `wip/*` branch, never a trunk: the arguments come from
//!   [`cake_core::trunk::wip_push_args`], which refuses GitHub's default branch (read now, for
//!   `--github-repo`), the remote's recorded default and main, master and trunk.
//! - Always with a lease: on the full commit id the clone last fetched for the wip
//!   (`refs/remotes/<remote>/<wip>`). Before sending, origin is read again (`git ls-remote`):
//!   when origin holds anything else, it moved, and nothing is sent. The lease holds the same rule
//!   at the moment git sends, so a push made in between is refused by git, not overwritten.
//! - Only over a commit that is kept: some `backup/wip-*` branch must point at origin's commit
//!   (`cake stand --apply` makes it). Nothing is deleted, here or anywhere in cake stand.
//! - A wip origin does not have yet is refused: the first push of a wip is its owner's own.
//! - Never for an Empathic repository (`--github-repo empathic/...`, a remote URL that names an
//!   `empathic` owner, or a repository GitHub answers under an `empathic` name after a rename or
//!   transfer): nothing there is pushed without Bobby's signature, and this step has none. A URL
//!   on GitHub must name the `--github-repo` repository, and GitHub's `full_name` for it must be
//!   that same name, so the default branch read is the pushed repository's.
//! - The remote has one URL: exactly one push URL, the same as the URL it is read from, so the
//!   place the lease was checked is the place the push goes.
//! - One branch and nothing with it: every push carries `--no-recurse-submodules` and
//!   `--no-follow-tags` (from `push_args`), whatever the clone's config says.
//! - A dry run unless `--apply`: it reads, checks everything above, and prints the command.

use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};
use serde::Serialize;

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
    /// the commit the caller checked and means to send (`cake stand --all`: the commit it stood):
    /// refused, nothing sent, when the local wip is anything else
    pub expect_source: Option<&'a str>,
    /// the commit the caller read for origin's wip and means to lease on: refused when origin's
    /// wip, as fetched and as origin says now, is anything else
    pub expect_lease: Option<&'a str>,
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
    /// the backup branches that keep origin's commit
    pub backups: Vec<String>,
    /// `nothing to push`, `would push` (a dry run) or `pushed`
    pub state: String,
    /// the git command, as run or as it would run (empty when nothing is to be sent)
    pub command: String,
}

impl Outcome {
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
                "{state}: {} on {} {} -> {} (lease on {}; kept on {})\n  {}\n{}",
                self.wip,
                self.remote,
                short(&self.origin),
                short(&self.local),
                short(&self.origin),
                self.backups.join(", "),
                self.command,
                if state == "pushed" {
                    ""
                } else {
                    "dry run: nothing was sent; --apply sends it\n"
                }
            ),
        }
    }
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

fn commit_of(repo: &Path, r: &str) -> Option<String> {
    git(repo, &["rev-parse", "-q", "--verify", &format!("{r}^{{commit}}")])
        .ok()
        .filter(|s| !s.is_empty())
}

/// What the remote holds for `refs/heads/<wip>` right now, read from the remote itself.
fn on_remote(repo: &Path, remote: &str, wip: &str) -> Result<Option<String>> {
    let full = format!("refs/heads/{wip}");
    let out = git(repo, &["ls-remote", remote, &full])?;
    Ok(out.lines().find_map(|l| {
        let (sha, r) = l.split_once('\t')?;
        (r == full).then(|| sha.to_string())
    }))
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

/// Refuses an Empathic target: `github_repo` itself, or the remote's URL when it names an
/// `empathic` owner (on GitHub or anywhere else). A URL that mentions GitHub must name
/// `github_repo`, and one that mentions GitHub but cannot be read as a GitHub repository is
/// refused rather than skipped.
fn not_empathic(repo: &Path, remote: &str, github_repo: &str) -> Result<String> {
    let gr = cake_sign::repo_name(github_repo)?;
    let url = one_url(repo, remote)?;
    let named = github_name(&url);
    if gr.starts_with("empathic/")
        || url.to_ascii_lowercase().contains("empathic/")
        || named.as_deref().is_some_and(|n| n.starts_with("empathic/"))
    {
        bail!(
            "{} is an Empathic repository: nothing there is pushed without Bobby's signature, and cake stand --push has none. Queue the signed order instead (cake signed-orders --plan-order); nothing was sent",
            if gr.starts_with("empathic/") { &gr } else { &url }
        );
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
    Ok(gr)
}

/// Refuses unless GitHub, asked for `gr` now, answers with that same repository: GitHub follows a
/// renamed or transferred repository's old name, so a name that passed every check above could
/// still land in an Empathic repository, or another one. The answer's `full_name` must be `gr`
/// (case aside) and must not be an Empathic one. Returns the default branch GitHub gave.
fn github_says(github: &str, gr: &str) -> Result<String> {
    let r = cake_gh::client::repository(github, gr)?;
    let Some(full) = r.full_name.map(|n| n.to_ascii_lowercase()) else {
        bail!(
            "GitHub did not say which repository {gr} is (no full_name), so a rename or transfer cannot be ruled out; nothing was sent"
        );
    };
    if full.starts_with("empathic/") {
        bail!(
            "GitHub answers {gr} with {full}, an Empathic repository (renamed or transferred): nothing there is pushed without Bobby's signature, and cake stand --push has none; nothing was sent"
        );
    }
    if full != gr.to_ascii_lowercase() {
        bail!(
            "GitHub answers {gr} with {full}: the repository was renamed or transferred, so the push would land somewhere --github-repo does not name. Point the remote and --github-repo at {full}; nothing was sent"
        );
    }
    Ok(r.default_branch)
}

/// Push the stood wip (see the module docs): every check first, then, with `apply`, the one
/// leased push, then origin read back.
pub fn run(o: &Opts) -> Result<Outcome> {
    let (repo, remote, wip) = (o.repo, o.remote, o.wip);
    if remote.is_empty() || remote.starts_with('-') || remote.contains(char::is_whitespace) {
        bail!("`{remote}` is not a remote's name; nothing was sent");
    }
    if !wip.starts_with("wip/")
        || git(repo, &["check-ref-format", &format!("refs/heads/{wip}")]).is_err()
    {
        bail!("`{wip}` is not a wip branch (wip/*): cake stand --push pushes only a wip; nothing was sent");
    }
    let gr = not_empathic(repo, remote, o.github_repo)?;
    let Some(local) = commit_of(repo, &format!("refs/heads/{wip}")) else {
        bail!("there is no local branch {wip}; nothing was sent");
    };
    let Some(lease) = commit_of(repo, &format!("refs/remotes/{remote}/{wip}")) else {
        bail!(
            "{remote} has no {wip} as this clone last fetched it: the first push of a wip is its owner's own (git push -u {remote} {wip}); nothing was sent"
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
    let now = on_remote(repo, remote, wip)?;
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
        state: "nothing to push".into(),
        command: String::new(),
    };
    if local == lease {
        return Ok(out);
    }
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
    // the trunk as GitHub names it now, for the repository GitHub says it is: unread, nothing is
    // sent; a plan's own trunk, when the caller knows one, is a trunk too
    let default = github_says(o.github, &gr)?;
    let plan_trunk = o.plan_trunk.filter(|t| !t.is_empty()).unwrap_or(default.as_str());
    let trunks = cake_core::trunk::trunks(repo, remote, plan_trunk, &default)?;
    let args = cake_core::trunk::wip_push_args(
        "stand --push",
        &cake_core::trunk::Push {
            remote,
            branch: wip,
            lease: &lease,
            source: &local,
        },
        &trunks,
    )?;
    out.command = format!("git {}", args.join(" "));
    if !o.apply {
        out.state = "would push".into();
        return Ok(out);
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(e) = git(repo, &a) {
        // git's own words; why it refused (a lease, a hook, a protected branch, the network) is
        // for them to say, not for cake to guess
        bail!(
            "{remote} did not accept the push of {wip}. git said: {e}\n{lease} is kept on {}",
            out.backups.join(", ")
        );
    }
    let after = on_remote(repo, remote, wip)?;
    if after.as_deref() != Some(local.as_str()) {
        bail!(
            "after the push {remote} holds {} for {wip}, expected {local}; {lease} is kept on {}",
            after.as_deref().unwrap_or("no branch"),
            out.backups.join(", ")
        );
    }
    out.state = "pushed".into();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::github_name;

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
