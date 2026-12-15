//! A pinned commit is kept reachable on the wip's origin by a ref of its own,
//! `refs/cake/pins/<full sha>`, so a rewritten wip (a rebase, a force-push after merges, a squash
//! upstream) never drops what a derivation was cut from: the record at `id@sha` and the permalink
//! stay readable, and a Nix fetch names the ref and the rev (`fetchGit { ref; rev; }`).
//!
//! The namespace is hidden from branch and tag lists. Cake creates these refs and never deletes
//! one: there is no function here that removes a pin ref, and nothing that cleans up removes them.

use std::path::Path;

use anyhow::{Result, bail};

use crate::tree::git;

/// Where pin refs live.
pub const NS: &str = "refs/cake/pins/";

/// The pin ref of `sha` (a full 40-hex commit id).
pub fn name(sha: &str) -> String {
    format!("{NS}{sha}")
}

fn full(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The commit `remote`'s pin ref of `sha` names, when it has one (`git ls-remote`).
pub fn on_remote(repo: &Path, remote: &str, sha: &str) -> Result<Option<String>> {
    let out = git(repo, &["ls-remote", remote, &name(sha)], &[], None)?;
    Ok(out
        .lines()
        .find(|l| l.ends_with(&name(sha)))
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_string))
}

/// Keeps `sha` reachable on `remote`: pushes it to its pin ref (never forced: a pin ref is never
/// moved), then reads the ref back. Returns the ref's name. Refused, saying why, when `sha` is not
/// a full commit id, the repository does not hold that commit, the push is refused, or the ref is
/// not on `remote` naming `sha` afterwards: nothing may be pinned or cut from an unkept commit.
pub fn keep(repo: &Path, remote: &str, sha: &str) -> Result<String> {
    if !full(sha) {
        bail!("{sha:?} is not a full commit id: a pin is kept by its 40-hex sha");
    }
    if git(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")], &[], None).is_err() {
        bail!("{sha}: no such commit here to pin");
    }
    let r = name(sha);
    if on_remote(repo, remote, sha)?.as_deref() != Some(sha) {
        let args = crate::trunk::pin_push_args("pin", remote, sha)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Err(e) = git(repo, &args, &[], None) {
            bail!("{r}: {remote} did not take the pin ref, so {sha} is not kept: {e:#}");
        }
    }
    match on_remote(repo, remote, sha)? {
        Some(s) if s == sha => Ok(r),
        Some(s) => bail!("{r} on {remote} names {s}, not {sha}: a pin ref is never moved"),
        None => bail!("{r} is not on {remote} after the push, so {sha} is not kept"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_ref_is_named_by_the_full_sha_in_the_hidden_namespace() {
        let s = "f4894fd7c95072518aa8a44d5a489a4d33b81536";
        assert_eq!(name(s), format!("refs/cake/pins/{s}"));
        assert!(full(s));
        assert!(!full("f4894fd7c"));
        assert!(!full("main"));
    }
}
