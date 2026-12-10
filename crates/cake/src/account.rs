//! Which GitHub account cake acts as for a repository, as a targets file declares it (the `[[wip]]`
//! format `cake watch`, `cake where` and `cake serve ui` read), never taken from the caller's shell:
//!
//! ```toml
//! [[bakehouse]]
//! owner = "acme"
//! gh_user = "dana"         # every acme/* repository acts as dana
//!
//! [[wip]]
//! repo = "acme/lamp"
//! gh_user = "lamp-bot"     # this one repository acts as lamp-bot
//! ```
//!
//! A `[[wip]]` that names the repository decides, else its owner's `[[bakehouse]]`; the first file
//! that declares an account for the repository wins. GitHub names repositories and accounts
//! without regard to case, and so does this lookup: `Acme/Lamp` is `acme/lamp`.
//!
//! A declaration that cannot be used is an error, never a quiet fall back to whatever account the
//! shell has: a `gh_user` that is empty or not a GitHub login, one on a `[[wip]]` whose `repo` is
//! not `owner/name` or on a `[[bakehouse]]` whose `owner` is not a GitHub owner, and two different
//! accounts declared in one file for the same repository (or owner).
//!
//! This reads declarations only: no token is read, asked for or held here.

use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// The account a targets file declares for a repository (or its owner).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Declared {
    /// the GitHub login cake acts as, as the file spells it
    pub account: String,
    /// what declared it, e.g. `[[bakehouse]] owner = "acme" in /x/targets.toml`
    pub by: String,
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(rename = "wip", default)]
    wips: Vec<Row>,
    #[serde(rename = "bakehouse", default)]
    bakehouses: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    gh_user: Option<String>,
}

/// A GitHub login (or owner): 1 to 39 letters, digits and `-`, not starting or ending with `-`.
fn login_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// The account declared for `target` (`owner/name`) by the first of `files` that declares one: a
/// `[[wip]]` naming the repository, else its owner's `[[bakehouse]]`. A file that cannot be read or
/// parsed, or that holds a declaration that cannot be used (the module says which), is an error.
pub fn declared(target: &str, files: &[PathBuf]) -> Result<Option<Declared>> {
    let owner = target.split('/').next().unwrap_or("");
    for f in files {
        let text = std::fs::read_to_string(f)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let t: File = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let mut by_repo: Option<Declared> = None;
        let mut by_owner: Option<Declared> = None;
        for (table, key, rows) in [
            ("wip", "repo", &t.wips),
            ("bakehouse", "owner", &t.bakehouses),
        ] {
            for r in rows {
                let Some(account) = r.gh_user.as_deref() else {
                    continue;
                };
                let named = if key == "repo" { &r.repo } else { &r.owner };
                let named = named.as_deref().unwrap_or("");
                let by = format!("[[{table}]] {key} = \"{named}\" in {}", f.display());
                if !login_ok(account) {
                    bail!(
                        "{by}: gh_user = \"{account}\" is not a GitHub login; cake acts as no account it cannot name"
                    );
                }
                let usable = if key == "repo" {
                    cake_sign::repo_name(named).is_ok()
                } else {
                    login_ok(named)
                };
                if !usable {
                    bail!(
                        "{by}: gh_user = \"{account}\" is declared for `{named}`, which names no GitHub {}; cake acts as no account it cannot match",
                        if key == "repo" { "repository (owner/name)" } else { "owner" }
                    );
                }
                let hit = if key == "repo" {
                    named.eq_ignore_ascii_case(target)
                } else {
                    named.eq_ignore_ascii_case(owner)
                };
                if !hit {
                    continue;
                }
                let prior = if key == "repo" {
                    &mut by_repo
                } else {
                    &mut by_owner
                };
                match prior.as_ref().map(|d| (d.account.clone(), d.by.clone())) {
                    Some((a, first)) if !a.eq_ignore_ascii_case(account) => bail!(
                        "{target}: two accounts are declared, {a} ({first}) and {account} ({by}); cake acts as neither"
                    ),
                    Some(_) => {}
                    None => {
                        *prior = Some(Declared {
                            account: account.to_string(),
                            by,
                        })
                    }
                }
            }
        }
        if let Some(d) = by_repo.or(by_owner) {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> (tempfile::TempDir, Vec<PathBuf>) {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("targets.toml");
        std::fs::write(&f, text).unwrap();
        (d, vec![f])
    }

    #[test]
    fn the_repositorys_own_beats_its_owners_whatever_the_case() {
        let (_d, f) = file(
            "[[bakehouse]]\nowner = 'Acme'\ngh_user = 'dana'\n\n[[wip]]\nrepo = 'ACME/Lamp'\ngh_user = 'lamp-bot'\n",
        );
        assert_eq!(declared("acme/lamp", &f).unwrap().unwrap().account, "lamp-bot");
        let d = declared("acme/widget", &f).unwrap().unwrap();
        assert_eq!(d.account, "dana");
        assert!(d.by.starts_with("[[bakehouse]] owner = \"Acme\" in "), "{}", d.by);
        assert_eq!(declared("other/widget", &f).unwrap(), None);
    }

    #[test]
    fn a_declaration_that_cannot_be_used_is_an_error_not_a_fall_back() {
        for (text, says) in [
            ("[[wip]]\nrepo = 'acme/lamp'\ngh_user = ''\n", "not a GitHub login"),
            ("[[wip]]\nrepo = 'acme/lamp'\ngh_user = 'dana bot'\n", "not a GitHub login"),
            ("[[wip]]\nrepo = 'acme'\ngh_user = 'dana'\n", "names no GitHub repository"),
            ("[[wip]]\ngh_user = 'dana'\n", "names no GitHub repository"),
            ("[[bakehouse]]\nowner = 'acme/x'\ngh_user = 'dana'\n", "names no GitHub owner"),
            (
                "[[wip]]\nrepo = 'acme/lamp'\ngh_user = 'dana'\n[[wip]]\nrepo = 'Acme/Lamp'\ngh_user = 'erin'\n",
                "two accounts are declared",
            ),
            (
                "[[bakehouse]]\nowner = 'acme'\ngh_user = 'dana'\n[[bakehouse]]\nowner = 'ACME'\ngh_user = 'erin'\n",
                "two accounts are declared",
            ),
        ] {
            let (_d, f) = file(text);
            let e = declared("acme/lamp", &f).unwrap_err();
            assert!(format!("{e:#}").contains(says), "{text}: {e:#}");
        }
        // the same account twice, spelled two ways, is one declaration
        let (_d, f) = file(
            "[[wip]]\nrepo = 'acme/lamp'\ngh_user = 'dana'\n[[wip]]\nrepo = 'acme/LAMP'\ngh_user = 'Dana'\n",
        );
        assert_eq!(declared("acme/lamp", &f).unwrap().unwrap().account, "dana");
    }

    #[test]
    fn a_wip_without_an_account_declares_nothing() {
        let (_d, f) = file("[[wip]]\nrepo = 'acme/lamp'\nclone = '/x'\nbranch = 'wip/x'\ndir = '/x/cake'\n");
        assert_eq!(declared("acme/lamp", &f).unwrap(), None);
    }
}
