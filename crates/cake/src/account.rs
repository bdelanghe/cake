//! Which GitHub account a targets file declares for a repository: a `gh_user` on the `[[wip]]`
//! entry that names it (the format `cake watch`, `cake where` and `cake serve ui` read):
//!
//! ```toml
//! [[wip]]
//! repo = "acme/lamp"
//! clone = "/srv/acme/lamp"
//! branch = "wip/dana"
//! dir = "/srv/acme/lamp-cake"
//! gh_user = "lamp-bot"     # the account declared for acme/lamp
//! ```
//!
//! DECLARED ONLY, NOT YET USED TO ACT: `cake where` shows it, and no push or GitHub call of cake's
//! is made as it yet. Every one of them still runs as gh's own login and the shell's git
//! credentials.
//!
//! `[[bakehouse]] gh_user` is not read here: it names the login whose token READS that owner's shop
//! (bakehouses.rs), and the wip branch and PR author stay the active login's, so it is no account
//! to act as.
//!
//! The first file that declares an account for the repository wins. GitHub names repositories and
//! accounts without regard to case, and so does this lookup: `Acme/Lamp` is `acme/lamp`.
//!
//! A declaration that cannot be used is an error, never a quiet fall back to whatever account the
//! shell has: a `gh_user` that is empty or not a GitHub login, one on a `[[wip]]` whose `repo` is
//! not `owner/name`, and two different accounts declared in one file for the same repository.
//!
//! This reads declarations only: no token is read, asked for or held here.

use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// The account a targets file declares for a repository.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Declared {
    /// the GitHub login declared for the repository, as the file spells it (not yet used to act)
    pub account: String,
    /// what declared it, e.g. `[[wip]] repo = "acme/lamp" in /x/targets.toml`
    pub by: String,
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(rename = "wip", default)]
    wips: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    gh_user: Option<String>,
}

/// A GitHub login: 1 to 39 letters, digits and `-`, not starting or ending with `-`.
fn login_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// The account declared for `target` (`owner/name`) by the first of `files` whose `[[wip]]` naming
/// the repository has a `gh_user`. A file that cannot be read or parsed, or that holds a
/// declaration that cannot be used (the module says which), is an error.
pub fn declared(target: &str, files: &[PathBuf]) -> Result<Option<Declared>> {
    for f in files {
        let text = std::fs::read_to_string(f)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let t: File = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let mut found: Option<Declared> = None;
        for r in &t.wips {
            let Some(account) = r.gh_user.as_deref() else {
                continue;
            };
            let named = r.repo.as_deref().unwrap_or("");
            let by = format!("[[wip]] repo = \"{named}\" in {}", f.display());
            if !login_ok(account) {
                bail!(
                    "{by}: gh_user = \"{account}\" is not a GitHub login; cake declares no account it cannot name"
                );
            }
            if cake_sign::repo_name(named).is_err() {
                bail!(
                    "{by}: gh_user = \"{account}\" is declared for `{named}`, which names no GitHub repository (owner/name); cake declares no account it cannot match"
                );
            }
            if !named.eq_ignore_ascii_case(target) {
                continue;
            }
            match found.as_ref().map(|d| (d.account.clone(), d.by.clone())) {
                Some((a, first)) if !a.eq_ignore_ascii_case(account) => bail!(
                    "{target}: two accounts are declared, {a} ({first}) and {account} ({by}); cake declares neither"
                ),
                Some(_) => {}
                None => {
                    found = Some(Declared {
                        account: account.to_string(),
                        by,
                    })
                }
            }
        }
        if found.is_some() {
            return Ok(found);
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
    fn the_repositorys_own_wip_declares_it_whatever_the_case() {
        let (_d, f) = file("[[wip]]\nrepo = 'ACME/Lamp'\ngh_user = 'lamp-bot'\n");
        let d = declared("acme/lamp", &f).unwrap().unwrap();
        assert_eq!(d.account, "lamp-bot");
        assert!(d.by.starts_with("[[wip]] repo = \"ACME/Lamp\" in "), "{}", d.by);
        assert_eq!(declared("acme/widget", &f).unwrap(), None);
    }

    /// `[[bakehouse]] gh_user` names the login whose token reads the owner's shop, never an account
    /// to act as: it declares nothing here, for any repository of the owner.
    #[test]
    fn a_bakehouse_gh_user_declares_no_account() {
        let (_d, f) = file("[[bakehouse]]\nowner = 'acme'\ngh_user = 'acme-reader'\n");
        assert_eq!(declared("acme/lamp", &f).unwrap(), None);
        let (_d, f) = file(
            "[[bakehouse]]\nowner = 'acme'\ngh_user = 'acme-reader'\n\n[[wip]]\nrepo = 'acme/lamp'\ngh_user = 'lamp-bot'\n",
        );
        assert_eq!(declared("acme/lamp", &f).unwrap().unwrap().account, "lamp-bot");
        assert_eq!(declared("acme/widget", &f).unwrap(), None);
    }

    #[test]
    fn a_declaration_that_cannot_be_used_is_an_error_not_a_fall_back() {
        for (text, says) in [
            ("[[wip]]\nrepo = 'acme/lamp'\ngh_user = ''\n", "not a GitHub login"),
            ("[[wip]]\nrepo = 'acme/lamp'\ngh_user = 'dana bot'\n", "not a GitHub login"),
            ("[[wip]]\nrepo = 'acme'\ngh_user = 'dana'\n", "names no GitHub repository"),
            ("[[wip]]\ngh_user = 'dana'\n", "names no GitHub repository"),
            (
                "[[wip]]\nrepo = 'acme/lamp'\ngh_user = 'dana'\n[[wip]]\nrepo = 'Acme/Lamp'\ngh_user = 'erin'\n",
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
