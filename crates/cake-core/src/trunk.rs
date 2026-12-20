//! The trunk guard: cake never pushes to a trunk.
//!
//! Every `git push` cake runs is built by [`push_args`] (a land's, from a [`SealedRepo`]),
//! [`plain_push_args`] (`cake pr push` and `cake pr open`: from a [`SealedRepo`], no lease), or
//! [`named_push_args`] (the others), and each refuses a trunk. A
//! trunk moves only by a pull request merging, which `cake land` asks GitHub for and, where the
//! repository is gated, only with a signature. A slice's branch is checked with the same
//! [`refuse`] when a plan is read for serving, so no pull request is opened from a trunk either.
//!
//! What counts as a trunk, for a push to `remote` from the clone at `repo` ([`trunks`]):
//! the repository's default branch as GitHub says it at the time of the push, the plan's trunk,
//! the branch the clone records as the remote's default (`refs/remotes/<remote>/HEAD`), and the
//! names in [`ALWAYS`] whatever the plan says. GitHub's answer is the one that cannot be left
//! out: the clone's record is absent in many clones and anyone can rewrite it
//! (`git remote set-head`), and a plan names its own trunk. [`trunks`] takes that answer from its
//! caller (this crate does not talk to GitHub) and refuses an empty one, so a caller that could
//! not read it has no trunk list and pushes nothing.
//!
//! This is cake seeing where it pushes. It is not a lock on the repository: whoever holds a
//! token that may push can run `git push` without cake. And it sees the names cake gives git,
//! not what git then does with them:
//! - the default branch is read for the repository the caller names (`--github-repo`); nothing
//!   here checks that `remote` is that repository;
//! - a `pushurl`, or a `url.<base>.pushInsteadOf` rewrite, in git's configuration sends the push
//!   somewhere other than the remote's name suggests;
//! - a server-side rule or hook is GitHub's, and is not read here.
//!
//! A land's push ([`push_args`], [`commit_push_args`]) goes further: it runs in a fresh scratch
//! repository ([`crate::seal`]) with no hooks, no signing-key command and no remote, to an
//! explicit URL, so none of the clone's configuration below applies to it.
//!
//! What git runs on the way: every other push is `git -c core.fsmonitor=false push …`, so no
//! fsmonitor program from the clone's configuration is started by it. The clone's hooks still
//! run, on purpose: signed-serve pushes through the repository's pre-push hook (signed.rs,
//! docs/signing.md). Ambient credentials are left alone too (a credential helper, or the
//! `http.https://github.com/.extraheader` that actions/checkout writes and the `eat` job pushes
//! with); [`token_push_args`] is the push for when cake brings its own token, and empties the
//! extra headers first so that no configured header goes along with it or replaces it. What a
//! `-c` cannot reach is the caller's to close: `GIT_SSH_COMMAND` in git's environment beats
//! `core.sshCommand`, a `url.<base>.insteadOf` rewrite has no fixed key to reset (a
//! `pushInsteadOf` does not apply to a remote with an explicit `pushurl`), and an extra header
//! set for a longer URL (`http.https://github.com/owner/.extraheader`) is more specific than
//! the one reset here.
//!
//! Changing a pull request's base (the `PATCH` that `cake serve pr --update` sends) does not
//! pass through here, on purpose: it moves no branch and puts no commit on a trunk. It only
//! says where a later merge would go, and the merge is `cake land`'s, which reads the base again
//! and lands only a pull request whose base is the trunk. The base cake asks for is never free
//! text either: it is the plan's trunk or the branch of the slice below (`cake_gh::wants`, held
//! by a test there).

use crate::seal::SealedRepo;
use anyhow::{bail, Result};
use std::path::Path;

/// Branch names that are a trunk in every repository, whatever a plan says.
pub const ALWAYS: &[&str] = &["main", "master", "trunk"];

/// git's verb for a push, named once here; a caller that matches the word (`cake pr push`) uses
/// this, so no other source file writes it.
pub const PUSH_VERB: &str = "push";

/// `branch` without a leading `refs/heads/`.
fn short(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

/// The trunks of a push to `remote` from the clone at `repo`, for a plan whose trunk is
/// `plan_trunk`: `github_default` (the repository's default branch, read from GitHub by the
/// caller just before the push), the plan's trunk, the remote's default branch as the clone
/// records it (absent when the clone has no such record), and [`ALWAYS`]. An empty
/// `github_default` is an error: without GitHub's answer there is no list and nothing to push
/// with.
pub fn trunks(
    repo: &Path,
    remote: &str,
    plan_trunk: &str,
    github_default: &str,
) -> Result<Vec<String>> {
    if short(github_default).trim().is_empty() {
        bail!(
            "the repository's default branch was not read from GitHub, so cake cannot tell which branch is its trunk; nothing is pushed"
        );
    }
    let mut out: Vec<String> = ALWAYS.iter().map(|s| s.to_string()).collect();
    out.push(short(github_default).to_string());
    out.push(short(plan_trunk).to_string());
    // the pinned git, sealed (a read inside the clone: it needs no home of anyone's); a read
    // that fails is an error, never "no record" (fewer trunks would refuse less)
    let o = crate::pinned_tools::sealed_git(Path::new("/"))?
        .args(crate::git_guard::args(crate::git_guard::Reach::Https)?)
        .arg("-C")
        .arg(repo)
        .args(["symbolic-ref", "-q", &format!("refs/remotes/{remote}/HEAD")])
        .stdin(std::process::Stdio::null())
        .output()?;
    match o.status.code() {
        Some(0) => {
            let full = String::from_utf8_lossy(&o.stdout);
            if let Some(b) = full
                .trim()
                .strip_prefix(&format!("refs/remotes/{remote}/"))
            {
                out.push(b.to_string());
            }
        }
        // `symbolic-ref -q`: 1 is "not a symbolic ref" (the clone records no default branch)
        Some(1) => {}
        _ => bail!(
            "git symbolic-ref refs/remotes/{remote}/HEAD in {}: {}; nothing is pushed",
            repo.display(),
            crate::seal::redact(String::from_utf8_lossy(&o.stderr).trim())
        ),
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Refuses `branch` as the target of `what` (a few words, for the message) when it is one of
/// `trunks`, or is not a plain branch name at all: empty, `HEAD`, a name with a `:` or a leading
/// `+` or `-` (a refspec or an option, not a branch), a ref outside `refs/heads/`, or a full ref
/// name of any kind. A trunk is refused as a trunk by either of its names; any other
/// `refs/heads/<b>` is refused too, because a caller that goes on to use the name it was given
/// would read `refs/heads/refs/heads/<b>` where the push writes `refs/heads/<b>`: a branch is
/// given by its short name, so the name cake checks is the name it pushes.
pub fn refuse<S: AsRef<str>>(what: &str, branch: &str, trunks: &[S]) -> Result<()> {
    let b = short(branch);
    if b.is_empty()
        || b == "HEAD"
        || b.starts_with("refs/")
        || b.starts_with(['+', '-'])
        || b.contains([':', ' ', '*', '^', '~', '\\'])
    {
        bail!("{what}: `{branch}` is not a branch name; nothing was sent");
    }
    if trunks.iter().any(|t| short(t.as_ref()) == b) || ALWAYS.contains(&b) {
        bail!(
            "{what}: `{b}` is a trunk, and cake never pushes to a trunk or opens a pull request from one: a trunk moves only when a pull request merges. Nothing was sent"
        );
    }
    if branch.starts_with("refs/") {
        bail!(
            "{what}: `{branch}` is a full ref name; give the branch by its short name (`{b}`), so the name cake checks is the name it pushes; nothing was sent"
        );
    }
    Ok(())
}

/// One push of one slice branch.
pub struct Push<'a> {
    pub remote: &'a str,
    /// the branch on the remote that moves
    pub branch: &'a str,
    /// the commit the remote must hold there for the push to go through (empty: no branch yet)
    pub lease: &'a str,
    /// what is pushed: a commit or a local ref
    pub source: &'a str,
}

/// The arguments git runs with to push a commit cake made and sealed ([`SealedRepo`]) to `url`:
/// `-c core.fsmonitor=false push -q --atomic --no-verify --force-with-lease=refs/heads/<b>:<lease>`
/// of `refs/cake/out` to `refs/heads/<b>`, to exactly one branch. The caller runs them with
/// [`SealedRepo::transport`] (the scratch repository, `core.hooksPath=/dev/null`, no signing key
/// command). `url` is built from the repository's name by [`crate::seal::remote_url`], never a
/// remote's name, and the source is the one ref the scratch repository has, so no `pushurl`,
/// `pushInsteadOf`, hook or ref of the state clone is in the way, and no name can stand for the
/// commit. It refuses a trunk before it returns anything to run.
pub fn push_args<S: AsRef<str>>(
    what: &str,
    sealed: &SealedRepo,
    url: &str,
    branch: &str,
    lease: &str,
    trunks: &[S],
) -> Result<Vec<String>> {
    refuse(what, branch, trunks)?;
    if short(branch).starts_with("wip/") && !is_commit_id(lease) {
        bail!(
            "{what}: the wip `{}` is pushed only with a lease on the full commit id origin holds for it, and `{lease}` is not one; nothing was sent",
            short(branch)
        );
    }
    if url.is_empty() || url.starts_with('-') || url.contains(char::is_whitespace) {
        bail!(
            "{what}: `{}` is not a URL to push to; nothing was sent",
            crate::seal::redact(url)
        );
    }
    if lease.starts_with('-') || lease.contains(|c: char| c == ':' || c.is_whitespace()) {
        bail!("{what}: `{lease}` is not a commit to lease on; nothing was sent");
    }
    if short(branch).is_empty() || branch.contains(|c: char| c == ':' || c.is_whitespace()) {
        bail!("{what}: `{branch}` is not a branch to push to; nothing was sent");
    }
    let _ = sealed.commit();
    let b = short(branch);
    Ok(vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        PUSH_VERB.to_string(),
        "-q".to_string(),
        // all or nothing, and no pre-push hook whatever a configuration says
        "--atomic".to_string(),
        "--no-verify".to_string(),
        format!("--force-with-lease=refs/heads/{b}:{lease}"),
        "--no-recurse-submodules".to_string(),
        "--no-follow-tags".to_string(),
        "--".to_string(),
        url.to_string(),
        format!("{}:refs/heads/{b}", crate::seal::OUT_REF),
    ])
}

/// [`push_args`] for the push of one exact commit over one exact commit (`cake land --queue`: the
/// signed commit onto a pull request's branch): the lease must be a full commit id, never "no
/// branch". The source needs no check: a [`SealedRepo`] holds one full commit id, made or
/// rehashed by cake.
pub fn commit_push_args<S: AsRef<str>>(
    what: &str,
    sealed: &SealedRepo,
    url: &str,
    branch: &str,
    lease: &str,
    trunks: &[S],
) -> Result<Vec<String>> {
    if !is_commit_id(lease) {
        bail!(
            "{what}: `{}` is moved only with a lease on the full commit id it was read at, and `{lease}` is not one; nothing was sent",
            short(branch)
        );
    }
    push_args(what, sealed, url, branch, lease, trunks)
}

/// The arguments git runs with to push a sealed commit ([`SealedRepo`]) to `url` as a plain push:
/// `-c core.fsmonitor=false push -q --atomic --no-verify --no-recurse-submodules --no-follow-tags
/// -- <url> refs/cake/out:refs/heads/<b>`, for `cake pr push` and `cake pr open`. No force and no
/// lease in any form, no `+` in the refspec, and one branch only: git itself refuses anything that
/// is not a new branch or a fast-forward of the remote's. The caller checks the remote's branch is
/// an ancestor first (so a refusal sends nothing) and reads the remote back after. It refuses a
/// trunk ([`refuse`]), a wip (`wip/*`, which moves only by the wip push and its lease), and a
/// branch that is empty, holds a `:`, whitespace or a `+` anywhere, starts with `-`, or is given as a
/// full ref name, before it returns anything to run. The caller runs them with [`SealedRepo::transport`].
pub fn plain_push_args<S: AsRef<str>>(
    what: &str,
    sealed: &SealedRepo,
    url: &str,
    branch: &str,
    trunks: &[S],
) -> Result<Vec<String>> {
    refuse(what, branch, trunks)?;
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains(|c: char| c == ':' || c == '+' || c.is_whitespace())
    {
        bail!("{what}: `{branch}` is not a branch to push to; nothing was sent");
    }
    if short(branch).starts_with("wip/") {
        bail!(
            "{what}: `{}` is a wip, and a wip is pushed only by the wip push, with its lease; nothing was sent",
            short(branch)
        );
    }
    if url.is_empty() || url.starts_with('-') || url.contains(char::is_whitespace) {
        bail!(
            "{what}: `{}` is not a URL to push to; nothing was sent",
            crate::seal::redact(url)
        );
    }
    let _ = sealed.commit();
    let b = short(branch);
    Ok(vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        PUSH_VERB.to_string(),
        "-q".to_string(),
        "--atomic".to_string(),
        "--no-verify".to_string(),
        "--no-recurse-submodules".to_string(),
        "--no-follow-tags".to_string(),
        "--".to_string(),
        url.to_string(),
        format!("{}:refs/heads/{b}", crate::seal::OUT_REF),
    ])
}

/// The arguments git runs with to push a named source to a named remote as a plain push:
/// `-c core.fsmonitor=false push -q --no-recurse-submodules --no-follow-tags -- <remote>
/// <source>:refs/heads/<b>`, for `cake box push --repo`. No force and no lease in any form, no
/// `+` in the refspec, and one branch only: git itself refuses anything that is not a new branch
/// or a fast-forward of the remote's. It refuses a trunk ([`refuse`]), a wip, and a remote, a
/// branch or a source that is empty or could be read as an option, a branch or a source that
/// carries a refspec of its own (`:`, `+` or white space), or a remote with white space in it,
/// before it returns anything to run.
pub fn named_plain_push_args<S: AsRef<str>>(
    what: &str,
    remote: &str,
    branch: &str,
    source: &str,
    trunks: &[S],
) -> Result<Vec<String>> {
    refuse(what, branch, trunks)?;
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains(|c: char| c == ':' || c == '+' || c.is_whitespace())
    {
        bail!("{what}: `{branch}` is not a branch to push to; nothing was sent");
    }
    if short(branch).starts_with("wip/") {
        bail!(
            "{what}: `{}` is a wip, and a wip is pushed only by the wip push, with its lease; nothing was sent",
            short(branch)
        );
    }
    if remote.is_empty() || remote.starts_with('-') || remote.contains(char::is_whitespace) {
        bail!("{what}: `{}` is not a remote to push to; nothing was sent", crate::seal::redact(remote));
    }
    if source.is_empty()
        || source.starts_with('-')
        || source.contains(|c: char| c == ':' || c == '+' || c.is_whitespace())
    {
        bail!("{what}: `{source}` is not a commit or a ref to push; nothing was sent");
    }
    let b = short(branch);
    Ok(vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        PUSH_VERB.to_string(),
        "-q".to_string(),
        "--no-recurse-submodules".to_string(),
        "--no-follow-tags".to_string(),
        "--".to_string(),
        remote.to_string(),
        format!("{source}:refs/heads/{b}"),
    ])
}

/// The arguments git runs with to push `p` to the remote it names (`-c core.fsmonitor=false push
/// …`): with a lease, to exactly one branch, for the pushes that are not a land's (a slice, a
/// stand, a wip, a pull request's opening). It refuses a trunk before it returns anything to
/// run. The remote and the source follow a `--`, and neither may look like an option or carry a
/// refspec of its own, so nothing a caller passes is read by git as a flag or a second target.
/// It names a remote and a source by name: a land does not use it, because a name can be
/// resolved by the repository it runs in ([`push_args`] takes a [`SealedRepo`]).
pub fn named_push_args<S: AsRef<str>>(what: &str, p: &Push, trunks: &[S]) -> Result<Vec<String>> {
    refuse(what, p.branch, trunks)?;
    // a wip is someone's work: it moves only over the exact commit origin was seen to hold, never
    // with "expect no branch" (an empty lease) and never with a name git would resolve
    if short(p.branch).starts_with("wip/") && !is_commit_id(p.lease) {
        bail!(
            "{what}: the wip `{}` is pushed only with a lease on the full commit id origin holds for it, and `{}` is not one; nothing was sent",
            short(p.branch),
            p.lease
        );
    }
    if p.remote.is_empty() || p.remote.starts_with('-') || p.remote.contains(char::is_whitespace) {
        bail!(
            "{what}: `{}` is not a remote's name; nothing was sent",
            p.remote
        );
    }
    if p.source.is_empty()
        || p.source.starts_with(['-', '+'])
        || p.source.contains(|c: char| c == ':' || c.is_whitespace())
    {
        bail!(
            "{what}: `{}` is not a commit or a ref to push; nothing was sent",
            p.source
        );
    }
    if p.lease.starts_with('-') || p.lease.contains(|c: char| c == ':' || c.is_whitespace()) {
        bail!("{what}: `{}` is not a commit to lease on; nothing was sent", p.lease);
    }
    let b = short(p.branch);
    Ok(vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        PUSH_VERB.to_string(),
        "-q".to_string(),
        format!("--force-with-lease=refs/heads/{b}:{}", p.lease),
        // one branch and nothing else: no submodule pushed along (push.recurseSubmodules) and no
        // tag carried with it (push.followTags), whatever the clone's config says
        "--no-recurse-submodules".to_string(),
        "--no-follow-tags".to_string(),
        "--".to_string(),
        p.remote.to_string(),
        format!("{}:refs/heads/{b}", p.source),
    ])
}

/// The configuration [`token_push_args`] puts before the push: an empty `http.extraHeader`
/// empties the list of extra headers, and the same for `https://github.com/` (a URL-specific key
/// beats a plain one, so the plain reset alone would leave actions/checkout's header in place).
pub const NO_EXTRA_HEADERS: [&str; 4] = [
    "-c",
    "http.extraHeader=",
    "-c",
    "http.https://github.com/.extraheader=",
];

/// [`push_args`] for a push that carries a token cake got itself: the same push, after
/// [`NO_EXTRA_HEADERS`], so no `Authorization` header from git's configuration is sent beside
/// that token or instead of it. Not for an ambient push: it would drop the header that push
/// authenticates with.
pub fn token_push_args<S: AsRef<str>>(what: &str, p: &Push, trunks: &[S]) -> Result<Vec<String>> {
    let push = named_push_args(what, p, trunks)?;
    Ok(NO_EXTRA_HEADERS
        .iter()
        .map(|s| s.to_string())
        .chain(push)
        .collect())
}

/// The arguments git runs with to create `refs/cake/pins/<sha>` on `remote`, naming `sha`: a pin
/// ref, never a branch, so never a trunk. Create only: the empty lease makes git refuse the push
/// when the ref is already there, so a pin ref is never moved, and nothing here deletes one.
pub fn pin_push_args(what: &str, remote: &str, sha: &str) -> Result<Vec<String>> {
    if remote.is_empty() || remote.starts_with('-') || remote.contains(char::is_whitespace) {
        bail!(
            "{what}: `{}` is not a remote's name; nothing was sent",
            crate::seal::redact(remote)
        );
    }
    if !is_commit_id(sha) || sha.bytes().any(|b| b.is_ascii_uppercase()) {
        bail!("{what}: `{sha}` is not a full lowercase commit id; nothing was sent");
    }
    let r = format!("refs/cake/pins/{sha}");
    Ok(vec![
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        PUSH_VERB.to_string(),
        "-q".to_string(),
        format!("--force-with-lease={r}:"),
        "--no-recurse-submodules".to_string(),
        "--no-follow-tags".to_string(),
        "--".to_string(),
        remote.to_string(),
        format!("{sha}:{r}"),
    ])
}

/// A full commit id: 40 hex digits (sha1) or 64 (sha256).
pub fn is_commit_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The push of a wip branch (`wip/*` only): [`push_args`], after checking that the branch is a
/// wip and that both the lease and what is pushed are full commit ids. So a wip push always
/// leases (the check in [`push_args`] holds it too), never goes to a trunk, and pushes the exact
/// commit its caller verified, not whatever a ref name points at when git runs.
pub fn wip_push_args<S: AsRef<str>>(what: &str, p: &Push, trunks: &[S]) -> Result<Vec<String>> {
    if !short(p.branch).starts_with("wip/") {
        bail!(
            "{what}: `{}` is not a wip branch (wip/*), and only a wip is pushed this way; nothing was sent",
            p.branch
        );
    }
    if !is_commit_id(p.source) {
        bail!(
            "{what}: `{}` is not a full commit id, and a wip is pushed only as the exact commit cake checked; nothing was sent",
            p.source
        );
    }
    named_push_args(what, p, trunks)
}

/// The push of one exact commit over one exact commit, to a branch that is no trunk, by name
/// (`cake stand --merge`): [`named_push_args`], after checking that both the lease and what is
/// pushed are full commit ids. A land's push is [`commit_push_args`], which takes a
/// [`SealedRepo`].
fn named_commit_push_args<S: AsRef<str>>(what: &str, p: &Push, trunks: &[S]) -> Result<Vec<String>> {
    if !is_commit_id(p.lease) {
        bail!(
            "{what}: `{}` is moved only with a lease on the full commit id it was read at, and `{}` is not one; nothing was sent",
            short(p.branch),
            p.lease
        );
    }
    if !is_commit_id(p.source) {
        bail!(
            "{what}: `{}` is not a full commit id, and `{}` is pushed only as the exact commit cake made; nothing was sent",
            p.source,
            short(p.branch)
        );
    }
    named_push_args(what, p, trunks)
}

/// The push of a pull request's branch that `cake stand --merge` stood (no `wip/*`: a wip has
/// [`wip_push_args`]): [`named_commit_push_args`], one exact commit over the exact commit origin was
/// seen to hold, never to a trunk. Whether it is a fast-forward (the lease an ancestor of what is
/// pushed) is the caller's to check before it asks: this sees names, not history.
pub fn stood_push_args<S: AsRef<str>>(what: &str, p: &Push, trunks: &[S]) -> Result<Vec<String>> {
    if short(p.branch).starts_with("wip/") {
        bail!(
            "{what}: `{}` is a wip branch, and a wip is pushed only by the wip push; nothing was sent",
            p.branch
        );
    }
    named_commit_push_args(what, p, trunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    // the tests below are about the named form
    use super::{named_commit_push_args as commit_push_args, named_push_args as push_args};

    #[test]
    fn a_pin_push_creates_one_pin_ref_and_never_moves_one() {
        let s = "f4894fd7c95072518aa8a44d5a489a4d33b81536";
        let a = pin_push_args("pin", "origin", s).unwrap();
        let r = format!("refs/cake/pins/{s}");
        assert!(a.contains(&format!("--force-with-lease={r}:")));
        assert_eq!(a.last().unwrap(), &format!("{s}:{r}"));
        assert!(!a.iter().any(|x| x.starts_with('+') || x == "--force" || x == "--delete"));
        assert!(pin_push_args("pin", "origin", "f4894fd7c").is_err());
        assert!(pin_push_args("pin", "origin", &s.to_uppercase()).is_err());
        assert!(pin_push_args("pin", "--mirror", s).is_err());
    }

    fn p<'a>(branch: &'a str) -> Push<'a> {
        Push {
            remote: "origin",
            branch,
            lease: "abc",
            source: "def",
        }
    }

    #[test]
    fn a_slice_branch_is_pushed_with_a_lease_to_that_one_branch() {
        let a = push_args("serve", &p("cake/one"), &["main"]).unwrap();
        assert_eq!(
            a,
            [
                "-c",
                "core.fsmonitor=false",
                "push",
                "-q",
                "--force-with-lease=refs/heads/cake/one:abc",
                "--no-recurse-submodules",
                "--no-follow-tags",
                "--",
                "origin",
                "def:refs/heads/cake/one"
            ]
        );
    }

    /// The clone's hooks are not switched off: signed-serve pushes through the pre-push hook.
    #[test]
    fn a_push_keeps_the_clones_hooks_and_its_ambient_headers() {
        let a = push_args("serve", &p("cake/one"), &["main"]).unwrap();
        assert!(!a.iter().any(|x| x.contains("hooksPath")), "{a:?}");
        assert!(!a.iter().any(|x| x.to_ascii_lowercase().contains("extraheader")), "{a:?}");
    }

    #[test]
    fn a_push_with_a_token_empties_every_extra_header_first() {
        let a = token_push_args("serve", &p("cake/one"), &["main"]).unwrap();
        assert_eq!(
            a,
            [
                "-c",
                "http.extraHeader=",
                "-c",
                "http.https://github.com/.extraheader=",
                "-c",
                "core.fsmonitor=false",
                "push",
                "-q",
                "--force-with-lease=refs/heads/cake/one:abc",
                "--no-recurse-submodules",
                "--no-follow-tags",
                "--",
                "origin",
                "def:refs/heads/cake/one"
            ]
        );
        // the trunk guard still decides first
        let e = token_push_args("serve", &p("main"), &["main"]).unwrap_err();
        assert!(format!("{e}").contains("is a trunk"), "{e}");
    }

    #[test]
    fn a_remote_or_source_git_would_read_as_an_option_or_a_refspec_is_refused() {
        for remote in ["", "-origin", "--receive-pack=sh", "a b"] {
            let e = push_args(
                "serve",
                &Push {
                    remote,
                    ..p("cake/one")
                },
                &["main"],
            )
            .unwrap_err();
            assert!(format!("{e}").contains("not a remote's name"), "{remote}: {e}");
        }
        for source in ["", "--all", "+abc", "abc:refs/heads/main", "a b"] {
            let e = push_args(
                "serve",
                &Push {
                    source,
                    ..p("cake/one")
                },
                &["main"],
            )
            .unwrap_err();
            assert!(format!("{e}").contains("not a commit or a ref"), "{source}: {e}");
        }
        let e = push_args(
            "serve",
            &Push {
                lease: "abc:def",
                ..p("cake/one")
            },
            &["main"],
        )
        .unwrap_err();
        assert!(format!("{e}").contains("not a commit to lease on"), "{e}");
    }

    /// A clone git cannot read is an error, not a clone with no default branch: fewer trunks
    /// would refuse fewer pushes.
    #[test]
    fn a_clone_git_cannot_read_is_refused_not_taken_as_no_default_branch() {
        let d = tempfile::tempdir().unwrap();
        let e = trunks(&d.path().join("none"), "origin", "cake/base", "develop").unwrap_err();
        assert!(format!("{e}").contains("nothing is pushed"), "{e}");
    }

    /// The case the fixed names and the clone cannot see: the trunk is `develop`, the clone has
    /// no `refs/remotes/origin/HEAD`, and the plan names some other branch its trunk. GitHub's
    /// answer makes `develop` a trunk; no answer makes no list at all.
    #[test]
    fn githubs_default_branch_is_a_trunk_with_no_remote_head_and_none_read_is_refused() {
        let d = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(d.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let t = trunks(d.path(), "origin", "cake/base", "develop").unwrap();
        assert!(t.contains(&"develop".to_string()), "{t:?}");
        let e = push_args("restack", &p("develop"), &t).unwrap_err();
        assert!(format!("{e}").contains("is a trunk"), "{e}");
        assert!(push_args("restack", &p("cake/one"), &t).is_ok());
        for none in ["", "  ", "refs/heads/"] {
            let e = trunks(d.path(), "origin", "cake/base", none).unwrap_err();
            assert!(format!("{e}").contains("not read from GitHub"), "{none:?}: {e}");
        }
    }

    #[test]
    fn the_plans_trunk_is_refused_whatever_it_is_called() {
        for (branch, trunk) in [
            ("develop", "develop"),
            ("refs/heads/develop", "develop"),
            ("cake/trunk", "cake/trunk"),
            ("stack/1-one", "refs/heads/stack/1-one"),
        ] {
            let e = push_args("restack", &p(branch), &[trunk]).unwrap_err();
            assert!(format!("{e}").contains("is a trunk"), "{branch}: {e}");
        }
    }

    #[test]
    fn main_and_master_are_refused_when_the_plan_names_another_trunk() {
        for branch in ["main", "master", "trunk", "refs/heads/main"] {
            let e = push_args("watch", &p(branch), &["develop"]).unwrap_err();
            assert!(format!("{e}").contains("is a trunk"), "{branch}: {e}");
        }
    }

    #[test]
    fn what_is_not_a_branch_name_is_refused() {
        for branch in [
            "",
            "HEAD",
            "refs/tags/v1",
            "+cake/one",
            "--mirror",
            "cake/one:main",
            "cake/*",
        ] {
            let e = push_args("serve", &p(branch), &["main"]).unwrap_err();
            assert!(format!("{e}").contains("not a branch name"), "{branch}: {e}");
        }
    }

    #[test]
    fn the_remotes_default_branch_is_a_trunk() {
        let d = tempfile::tempdir().unwrap();
        let git = |a: &[&str]| {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(d.path())
                .args(a)
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-q"]);
        git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/release/next",
        ]);
        let t = trunks(d.path(), "origin", "develop", "main").unwrap();
        assert!(t.contains(&"release/next".to_string()), "{t:?}");
        assert!(t.contains(&"develop".to_string()) && t.contains(&"main".to_string()));
        assert!(refuse("serve", "release/next", &t).is_err());
        assert!(refuse("serve", "cake/one", &t).is_ok());
    }

    const OLD: &str = "1111111111111111111111111111111111111111";
    const NEW: &str = "2222222222222222222222222222222222222222";

    #[test]
    fn a_wip_is_pushed_only_with_a_lease_on_a_full_commit_id() {
        let a = wip_push_args(
            "stand --push",
            &Push {
                remote: "origin",
                branch: "wip/bob",
                lease: OLD,
                source: NEW,
            },
            &["main"],
        )
        .unwrap();
        assert_eq!(
            a,
            [
                "-c".to_string(),
                "core.fsmonitor=false".to_string(),
                "push".to_string(),
                "-q".to_string(),
                format!("--force-with-lease=refs/heads/wip/bob:{OLD}"),
                "--no-recurse-submodules".to_string(),
                "--no-follow-tags".to_string(),
                "--".to_string(),
                "origin".to_string(),
                format!("{NEW}:refs/heads/wip/bob"),
            ]
        );
        // no lease, a short id or a ref name: refused, by push_args itself too
        for lease in ["", "abc", "origin/wip/bob", &OLD[..39]] {
            let w = Push {
                remote: "origin",
                branch: "wip/bob",
                lease,
                source: NEW,
            };
            let e = wip_push_args("stand --push", &w, &["main"]).unwrap_err();
            assert!(format!("{e}").contains("only with a lease"), "{lease:?}: {e}");
            let e = push_args("stand --push", &w, &["main"]).unwrap_err();
            assert!(format!("{e}").contains("only with a lease"), "{lease:?}: {e}");
        }
        // what is pushed must be the exact commit, not a name
        let e = wip_push_args(
            "stand --push",
            &Push {
                remote: "origin",
                branch: "wip/bob",
                lease: OLD,
                source: "wip/bob",
            },
            &["main"],
        )
        .unwrap_err();
        assert!(format!("{e}").contains("not a full commit id"), "{e}");
    }

    #[test]
    fn the_wip_push_takes_only_a_wip_and_never_a_trunk() {
        for branch in ["main", "cake/one", "refs/heads/master", "wipx/bob"] {
            let e = wip_push_args(
                "stand --push",
                &Push {
                    remote: "origin",
                    branch,
                    lease: OLD,
                    source: NEW,
                },
                &["main"],
            )
            .unwrap_err();
            assert!(format!("{e}").contains("not a wip branch"), "{branch}: {e}");
        }
        // a wip that GitHub calls the default branch is a trunk, and is refused like one
        let d = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(d.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let t = trunks(d.path(), "origin", "main", "wip/bob").unwrap();
        let e = wip_push_args(
            "stand --push",
            &Push {
                remote: "origin",
                branch: "wip/bob",
                lease: OLD,
                source: NEW,
            },
            &t,
        )
        .unwrap_err();
        assert!(format!("{e}").contains("is a trunk"), "{e}");
    }

    #[test]
    fn a_stood_branch_is_pushed_only_leased_on_full_ids_never_a_wip_or_a_trunk() {
        let ok = |branch, lease, source| {
            stood_push_args("stand --push", &Push { remote: "origin", branch, lease, source }, &["main"])
        };
        let a = ok("feature/x", OLD, NEW).unwrap();
        assert!(a.contains(&format!("--force-with-lease=refs/heads/feature/x:{OLD}")), "{a:?}");
        assert!(a.contains(&format!("{NEW}:refs/heads/feature/x")), "{a:?}");
        for (branch, lease, source, says) in [
            ("wip/bob", OLD, NEW, "is a wip branch"),
            ("feature/x", "", NEW, "only with a lease"),
            ("feature/x", &OLD[..39], NEW, "only with a lease"),
            ("feature/x", OLD, "feature/x", "not a full commit id"),
            ("main", OLD, NEW, "is a trunk"),
        ] {
            let e = ok(branch, lease, source).unwrap_err();
            assert!(format!("{e}").contains(says), "{branch} {lease} {source}: {e}");
        }
    }

    #[test]
    fn an_exact_commit_is_pushed_over_an_exact_commit_to_one_branch() {
        let a = commit_push_args(
            "land",
            &Push {
                remote: "origin",
                branch: "fix/one",
                lease: OLD,
                source: NEW,
            },
            &["main"],
        )
        .unwrap();
        assert_eq!(
            a,
            [
                "-c".to_string(),
                "core.fsmonitor=false".to_string(),
                "push".to_string(),
                "-q".to_string(),
                format!("--force-with-lease=refs/heads/fix/one:{OLD}"),
                "--no-recurse-submodules".to_string(),
                "--no-follow-tags".to_string(),
                "--".to_string(),
                "origin".to_string(),
                format!("{NEW}:refs/heads/fix/one"),
            ]
        );
    }

    #[test]
    fn an_exact_commit_push_takes_no_name_no_missing_lease_and_no_trunk() {
        // no lease ("expect no branch"), a short id or a ref name: refused
        for lease in ["", "abc", "origin/fix/one", &OLD[..39]] {
            let e = commit_push_args(
                "land",
                &Push {
                    remote: "origin",
                    branch: "fix/one",
                    lease,
                    source: NEW,
                },
                &["main"],
            )
            .unwrap_err();
            assert!(format!("{e}").contains("only with a lease"), "{lease:?}: {e}");
        }
        // what is pushed is a commit id, never a name
        for source in ["", "HEAD", "fix/one", &NEW[..39]] {
            let e = commit_push_args(
                "land",
                &Push {
                    remote: "origin",
                    branch: "fix/one",
                    lease: OLD,
                    source,
                },
                &["main"],
            )
            .unwrap_err();
            assert!(format!("{e}").contains("not a full commit id"), "{source:?}: {e}");
        }
        // a trunk, by any of its names, and whatever GitHub calls the default branch
        for (branch, trunks) in [
            ("main", ["main"]),
            ("refs/heads/master", ["develop"]),
            ("develop", ["develop"]),
        ] {
            let e = commit_push_args(
                "land",
                &Push {
                    remote: "origin",
                    branch,
                    lease: OLD,
                    source: NEW,
                },
                &trunks,
            )
            .unwrap_err();
            assert!(format!("{e}").contains("is a trunk"), "{branch}: {e}");
        }
    }

    /// A tripwire, not a proof: no other source file in the workspace writes the literal
    /// `"push"`, so the plain way of adding a push site that skips `push_args` fails here. It
    /// does not see the word built some other way (`concat!`, a format string, a shell line),
    /// a push made by a program cake runs, or `hook.rs`, which is skipped by name. A reviewer
    /// still reads a change that runs git.
    const SEALED: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_sealed_push_sends_the_one_sealed_ref_to_an_explicit_url_with_a_lease() {
        let s = SealedRepo::fake(SEALED);
        let a = commit_push_args_sealed(&s, "https://github.com/o/r.git", "feat/x", SEALED);
        let a = a.unwrap();
        assert!(a.contains(&"--atomic".to_string()));
        assert!(a.contains(&"--no-verify".to_string()));
        assert!(a.contains(&format!("--force-with-lease=refs/heads/feat/x:{SEALED}")));
        let n = a.len();
        assert_eq!(a[n - 3], "--");
        assert_eq!(a[n - 2], "https://github.com/o/r.git");
        assert_eq!(a[n - 1], "refs/cake/out:refs/heads/feat/x");
    }

    fn commit_push_args_sealed(
        s: &SealedRepo,
        url: &str,
        branch: &str,
        lease: &str,
    ) -> Result<Vec<String>> {
        super::commit_push_args("cake land", s, url, branch, lease, &["main"])
    }

    #[test]
    fn a_sealed_push_refuses_a_trunk_a_short_lease_and_an_option_for_a_url() {
        let s = SealedRepo::fake(SEALED);
        assert!(commit_push_args_sealed(&s, "https://github.com/o/r.git", "main", SEALED).is_err());
        assert!(commit_push_args_sealed(&s, "https://github.com/o/r.git", "feat/x", "abc").is_err());
        assert!(commit_push_args_sealed(&s, "--upload-pack=x", "feat/x", SEALED).is_err());
        assert!(commit_push_args_sealed(&s, "origin x", "feat/x", SEALED).is_err());
        assert!(commit_push_args_sealed(&s, "", "feat/x", SEALED).is_err());
        assert!(commit_push_args_sealed(&s, "u", "feat/x:y", SEALED).is_err());
    }

    /// `cake pr push` and `cake pr open`: the same arguments for a new branch and for a
    /// fast-forward (git refuses anything else), with no force and no lease in any form.
    #[test]
    fn a_plain_push_has_no_force_and_no_lease_for_a_new_branch_or_a_fast_forward() {
        let s = SealedRepo::fake(SEALED);
        let url = "https://github.com/o/r.git";
        // a new branch, and a fast-forward of one the remote holds: the push is the same
        for branch in ["feat/new"] {
            let a = plain_push_args("pr push", &s, url, branch, &["main"]).unwrap();
            assert_eq!(
                a,
                [
                    "-c",
                    "core.fsmonitor=false",
                    "push",
                    "-q",
                    "--atomic",
                    "--no-verify",
                    "--no-recurse-submodules",
                    "--no-follow-tags",
                    "--",
                    url,
                    "refs/cake/out:refs/heads/feat/new"
                ]
            );
            let joined = a.join(" ");
            assert!(!joined.contains("force") && !joined.contains("lease"), "{joined}");
            for bad in ["-f", "--mirror", "--all", "--tags", "--delete", "--prune"] {
                assert!(!a.iter().any(|x| x == bad), "{bad} in {a:?}");
            }
            assert!(!a.iter().any(|x| x.starts_with('+')), "{a:?}");
        }
    }

    #[test]
    fn a_plain_push_refuses_a_trunk_a_wip_and_a_smuggled_refspec_or_option() {
        let s = SealedRepo::fake(SEALED);
        let url = "https://github.com/o/r.git";
        for branch in [
            "main",
            "master",
            "trunk",
            "release",
            "refs/heads/main",
            "wip/bob",
            "",
            "HEAD",
            "+feature",
            "fea+ture",
            "feature+",
            // a full ref name: a caller would check one ref and push another
            "refs/heads/feature",
            "refs/heads/refs/heads/feature",
            "refs/heads/feat/new",
            "feature:refs/heads/main",
            "--force-with-lease=x",
            "feature --force",
            "feature\t--force",
            "-f",
        ] {
            assert!(
                plain_push_args("pr push", &s, url, branch, &["main", "release"]).is_err(),
                "{branch:?} was not refused"
            );
        }
        for url in ["", "--upload-pack=x", "origin x"] {
            assert!(plain_push_args("pr push", &s, url, "feat/x", &["main"]).is_err(), "{url:?}");
        }
    }

    /// A branch given as a full ref name is refused by every builder, with the short name to give
    /// instead; one nested in a branch (`refs/heads/refs/heads/<b>`) is no branch name at all.
    #[test]
    fn a_full_ref_name_is_refused_with_its_short_name() {
        let s = SealedRepo::fake(SEALED);
        let url = "https://github.com/o/r.git";
        for (branch, short) in [("refs/heads/feature", "feature"), ("refs/heads/stack/1-one", "stack/1-one")] {
            let e = refuse("pr open", branch, &["main"]).unwrap_err().to_string();
            assert!(e.contains("is a full ref name") && e.contains(&format!("(`{short}`)")), "{branch}: {e}");
            let e = plain_push_args("pr push", &s, url, branch, &["main"]).unwrap_err().to_string();
            assert!(e.contains("is a full ref name"), "{branch}: {e}");
            let e = push_args("restack", &p(branch), &["main"]).unwrap_err().to_string();
            assert!(e.contains("is a full ref name"), "{branch}: {e}");
        }
        for branch in ["refs/heads/refs/heads/feature", "refs/heads/refs/tags/v1"] {
            let e = refuse("pr open", branch, &["main"]).unwrap_err().to_string();
            assert!(e.contains("is not a branch name"), "{branch}: {e}");
        }
        assert!(refuse("pr open", "feature", &["main"]).is_ok());
    }

    #[test]
    fn a_named_plain_push_refuses_a_plus_a_refspec_or_an_option_anywhere() {
        let remote = "ssh://box/home/u/r.git";
        let a = named_plain_push_args("box push", remote, "scratch/x", "HEAD", &["main"]).unwrap();
        assert_eq!(a.last().map(String::as_str), Some("HEAD:refs/heads/scratch/x"));
        assert!(!a.iter().any(|x| x.contains('+') || x.contains("force") || x.contains("lease")), "{a:?}");
        for branch in ["main", "wip/bob", "", "+scratch/x", "scra+tch/x", "scratch/x+", "scratch/x:refs/heads/main", "-f", "scratch/x --force"] {
            assert!(
                named_plain_push_args("box push", remote, branch, "HEAD", &["main"]).is_err(),
                "{branch:?} was not refused"
            );
        }
        // a full ref name: this builder refuses one, as pr push does; `cake box push` itself
        // takes `refs/heads/scratch/<name>` and pushes `scratch/<name>` (`scratch_branch`)
        for branch in ["refs/heads/scratch/x", "refs/heads/refs/heads/scratch/x"] {
            assert!(
                named_plain_push_args("box push", remote, branch, "HEAD", &["main"]).is_err(),
                "{branch:?} was not refused"
            );
        }
        for source in ["", "+HEAD", "HE+AD", "HEAD+", "HEAD:refs/heads/main", "--all", "HEAD x"] {
            assert!(
                named_plain_push_args("box push", remote, "scratch/x", source, &["main"]).is_err(),
                "{source:?} was not refused"
            );
        }
        for remote in ["", "--upload-pack=x", "origin x"] {
            assert!(named_plain_push_args("box push", remote, "scratch/x", "HEAD", &["main"]).is_err(), "{remote:?}");
        }
    }

    #[test]
    fn no_other_source_file_runs_a_push() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut found = Vec::new();
        let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(crates)
            .unwrap()
            .map(|e| e.unwrap().path().join("src"))
            .filter(|p| p.is_dir())
            .collect();
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs")
                    && !path.ends_with("cake-core/src/trunk.rs")
                    // the hook names git verbs to classify what an agent ran; it runs none
                    && !path.ends_with("cake/src/hook.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for (i, line) in text.lines().enumerate() {
                        if line.contains("\"push\"") {
                            found.push(format!("{}:{}", path.display(), i + 1));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "a push outside the trunk guard: {found:?}");
    }

    /// The same tripwire for the other ways a remote ref moves without the word `push`: git's
    /// transport programs, and GitHub's ref-writing requests (a ref, `updateRefs`,
    /// `createCommitOnBranch`, a merge). Each site that writes one is named here with why it may;
    /// a new one fails until a reviewer adds it. Like the first, it sees only these literals in
    /// non-comment lines: a path built some other way, or a program cake runs, it does not see.
    #[test]
    fn every_other_ref_write_is_a_named_site() {
        const WRITES: &[&str] = &[
            "send-pack",
            "receive-pack",
            "/git/refs",
            "updateRefs(",
            "createCommitOnBranch",
            "/merge\"",
            "/merge-async",
        ];
        // (file, literal): why it may
        const NAMED: &[(&str, &str)] = &[
            // keep_ref (creates a ref, never moves one) and swap_ref (the leased compare-and-swap
            // of signed-serve's push_commit, which takes only an unsigned commit cake rehashed)
            ("cake-gh/src/git_data.rs", "/git/refs"),
            ("cake-gh/src/git_data.rs", "updateRefs("),
            // `cake land --github-repo`'s squash merge-async, of the exact head `sha`
            ("cake-gh/src/land.rs", "/merge-async"),
            // the endpoint list the client is generated from
            ("cake-gh-gen/src/lib.rs", "/merge-async"),
            // `--signer github`'s scratch branch and commit, and the squash merge of exactly the
            // head the landing verified and pushed
            ("cake/src/land_prs.rs", "createCommitOnBranch"),
            ("cake/src/land_prs.rs", "/git/refs"),
            ("cake/src/land_prs.rs", "/merge\""),
            // a test's fake request
            ("cake/src/signed.rs", "/merge\""),
            // a test's stand-in receive-pack
            ("cake/src/wip_push.rs", "receive-pack"),
        ];
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut found = Vec::new();
        let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(crates)
            .unwrap()
            .map(|e| e.unwrap().path().join("src"))
            .filter(|p| p.is_dir())
            .collect();
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs")
                    && !path.ends_with("cake-core/src/trunk.rs")
                    && !path.ends_with("cake/src/hook.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for (i, line) in text.lines().enumerate() {
                        if line.trim_start().starts_with("//") {
                            continue;
                        }
                        for w in WRITES {
                            if line.contains(w)
                                && !NAMED.iter().any(|(f, n)| n == w && path.ends_with(f))
                            {
                                found.push(format!("{}:{} ({w})", path.display(), i + 1));
                            }
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "a ref write that is not a named site: {found:?}");
    }
}
