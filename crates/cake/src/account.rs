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
//! USED FOR GITHUB CALLS, NOT FOR PUSHES: with `--github gh`, `cake fetch`, `status`, `ice
//! --check`, `land` and `serve pr` send their GitHub requests for the repository as the declared
//! account ([`resolve`]: a token cake gets itself, checked against GitHub before it is used). Git
//! pushes still use the shell's git credentials, and a loopback fakehub has no accounts.
//!
//! The token: one in the shell (`GH_TOKEN`, else `GITHUB_TOKEN`) is used when GitHub says it is
//! the declared account's, and refused when it is another's (cake acts as the declared account or
//! not at all); without one, gh's keyring token for the account (`gh auth token --user`). No token
//! is ever printed, and none is put in the process environment: it goes to one client.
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
//! [`declared`] reads declarations only: no token is read, asked for or held by it.

use std::path::PathBuf;

use anyhow::{Result, bail};
use cake_gh::client::{Client, TOKEN_HOST, Token};
use serde::{Deserialize, Serialize};

/// The account a targets file declares for a repository.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Declared {
    /// the GitHub login declared for the repository, as the file spells it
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

/// Where a token for the declared account can come from, and who GitHub says a token is. [`Stores`]
/// is the real one; tests give their own.
pub trait Sources {
    /// a token in the caller's environment: (the variable, the token)
    fn env(&self) -> Option<(String, String)>;
    /// gh's keyring token for `account` on github.com; `None` when gh holds none for it
    fn keyring(&self, account: &str) -> Result<Option<String>>;
    /// the login GitHub says `token` belongs to (`GET /user`)
    fn login(&self, token: &str) -> Result<String>;
}

/// The real sources: the process environment, gh's keyring, and GitHub's `GET /user`.
pub struct Stores;

impl Sources for Stores {
    fn env(&self) -> Option<(String, String)> {
        ["GH_TOKEN", "GITHUB_TOKEN"].iter().find_map(|v| {
            std::env::var(v)
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .map(|t| (v.to_string(), t))
        })
    }

    fn keyring(&self, account: &str) -> Result<Option<String>> {
        // the keyring alone: no token or host of the caller's decides which one gh answers with
        let out = std::process::Command::new(cake_core::pinned_tools::gh()?)
            .args(["auth", "token", "--hostname", TOKEN_HOST, "--user", account])
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_ENTERPRISE_TOKEN")
            .env_remove("GITHUB_ENTERPRISE_TOKEN")
            .env_remove("GH_HOST")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| anyhow::anyhow!("gh auth token: {e}"))?;
        if !out.status.success() {
            return Ok(None);
        }
        let t = String::from_utf8(out.stdout)?.trim().to_string();
        Ok((!t.is_empty()).then_some(t))
    }

    fn login(&self, token: &str) -> Result<String> {
        let c = Client::with_token("gh", Token::new(token))?;
        let (st, v) = c.send(&cake_gh::Request {
            method: "GET".into(),
            path: "/user".into(),
            body: serde_json::Value::Null,
            slice: None,
        })?;
        if st >= 300 {
            bail!("GET /user -> {st}");
        }
        v["login"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("GET /user named no login"))
    }
}

/// The account cake acts as for a repository, with the token it acts with.
#[derive(Debug)]
pub struct Acting {
    /// the repository (`owner/name`)
    pub repo: String,
    /// the login, as GitHub spells it
    pub login: String,
    /// what declared it ([`Declared::by`])
    pub by: String,
    /// where the token came from: `GH_TOKEN`, `GITHUB_TOKEN` or `gh's keyring`
    pub source: String,
    token: Token,
}

impl Acting {
    /// One line for stderr: who cake acts as, why, and where the token came from (never the token).
    pub fn line(&self) -> String {
        format!(
            "github: {} as {} ({}; token from {})",
            self.repo, self.login, self.by, self.source
        )
    }

    /// The client that sends as this account: to github.com through gh, and nowhere else.
    pub fn client(self) -> Result<Client> {
        Client::with_token("gh", self.token)
    }
}

/// The token to act as `d.account` for `target`, checked against GitHub. A shell token
/// (`GH_TOKEN`, `GITHUB_TOKEN`) of another account is refused before any store is read; one of the
/// declared account is used; without one, gh's keyring token for the account, which GitHub must
/// also say is the declared account's. No token: an error, never a fall back to another account.
pub fn resolve(target: &str, d: &Declared, s: &dyn Sources) -> Result<Acting> {
    let want = &d.account;
    let acting = |login: String, source: String, token: String| Acting {
        repo: target.to_string(),
        login,
        by: d.by.clone(),
        source,
        token: Token::new(token),
    };
    if let Some((var, token)) = s.env() {
        let who = s.login(&token).map_err(|e| {
            anyhow::anyhow!(
                "{target}: {want} is declared ({}), and whose the shell's {var} is could not be read ({e:#}); cake acts as {want} or not at all",
                d.by
            )
        })?;
        if !who.eq_ignore_ascii_case(want) {
            bail!(
                "{target}: {want} is declared ({}), and the shell's {var} is {who}'s; cake does not act as another account: unset {var}, or set it to a token of {want}",
                d.by
            );
        }
        return Ok(acting(who, var, token));
    }
    let Some(token) = s.keyring(want)? else {
        bail!(
            "{target}: {want} is declared ({}), and cake has no token for it: `gh auth login --hostname {TOKEN_HOST}` as {want}, or set GH_TOKEN to one of its tokens; cake acts as {want} or not at all",
            d.by
        );
    };
    let who = s.login(&token).map_err(|e| {
        anyhow::anyhow!(
            "{target}: gh's keyring token for {want} could not be checked with GitHub ({e:#}); cake acts as {want} or not at all"
        )
    })?;
    if !who.eq_ignore_ascii_case(want) {
        bail!(
            "{target}: gh's keyring token for {want} is {who}'s, says GitHub; cake does not act as another account"
        );
    }
    Ok(acting(who, "gh's keyring".to_string(), token))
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

    /// Token sources with no gh and no GitHub: `logins` is what `GET /user` says of each token.
    struct Fake {
        env: Option<(&'static str, &'static str)>,
        keyring: Option<&'static str>,
        logins: &'static [(&'static str, &'static str)],
    }

    impl Sources for Fake {
        fn env(&self) -> Option<(String, String)> {
            self.env.map(|(v, t)| (v.to_string(), t.to_string()))
        }
        fn keyring(&self, _account: &str) -> Result<Option<String>> {
            Ok(self.keyring.map(str::to_string))
        }
        fn login(&self, token: &str) -> Result<String> {
            self.logins
                .iter()
                .find(|(t, _)| *t == token)
                .map(|(_, l)| l.to_string())
                .ok_or_else(|| anyhow::anyhow!("GET /user -> 401"))
        }
    }

    fn lamp_bot() -> Declared {
        Declared {
            account: "lamp-bot".into(),
            by: "[[wip]] repo = \"acme/lamp\" in /x/targets.toml".into(),
        }
    }

    #[test]
    fn the_keyring_token_of_the_declared_account_is_used_and_never_shown() {
        let s = Fake {
            env: None,
            keyring: Some("tok-lamp"),
            logins: &[("tok-lamp", "Lamp-Bot")],
        };
        let a = resolve("acme/lamp", &lamp_bot(), &s).unwrap();
        assert_eq!(a.login, "Lamp-Bot");
        assert_eq!(
            a.line(),
            "github: acme/lamp as Lamp-Bot ([[wip]] repo = \"acme/lamp\" in /x/targets.toml; token from gh's keyring)"
        );
        assert!(!format!("{a:?}").contains("tok-lamp"), "{a:?}");
        assert!(!a.line().contains("tok-lamp"));
        assert!(a.client().is_ok());
    }

    #[test]
    fn a_shell_token_of_the_declared_account_is_used() {
        let s = Fake {
            env: Some(("GH_TOKEN", "tok-env")),
            keyring: None,
            logins: &[("tok-env", "lamp-bot")],
        };
        let a = resolve("acme/lamp", &lamp_bot(), &s).unwrap();
        assert_eq!(a.source, "GH_TOKEN");
    }

    /// A shell token of someone else is refused, even when the keyring holds the declared account's.
    #[test]
    fn a_shell_token_of_another_account_is_refused() {
        let s = Fake {
            env: Some(("GITHUB_TOKEN", "tok-dana")),
            keyring: Some("tok-lamp"),
            logins: &[("tok-dana", "dana"), ("tok-lamp", "lamp-bot")],
        };
        let e = format!("{:#}", resolve("acme/lamp", &lamp_bot(), &s).unwrap_err());
        assert!(e.contains("GITHUB_TOKEN is dana's"), "{e}");
        assert!(!e.contains("tok-"), "{e}");
    }

    #[test]
    fn no_usable_token_is_an_error_not_a_fall_back() {
        let none = Fake {
            env: None,
            keyring: None,
            logins: &[],
        };
        let e = format!("{:#}", resolve("acme/lamp", &lamp_bot(), &none).unwrap_err());
        assert!(e.contains("cake has no token for it") && e.contains("gh auth login"), "{e}");
        // a keyring token GitHub says is another account's
        let other = Fake {
            env: None,
            keyring: Some("tok-x"),
            logins: &[("tok-x", "erin")],
        };
        let e = format!("{:#}", resolve("acme/lamp", &lamp_bot(), &other).unwrap_err());
        assert!(e.contains("is erin's"), "{e}");
        // one GitHub refuses
        let bad = Fake {
            env: None,
            keyring: Some("tok-revoked"),
            logins: &[],
        };
        let e = format!("{:#}", resolve("acme/lamp", &lamp_bot(), &bad).unwrap_err());
        assert!(e.contains("could not be checked") && !e.contains("tok-revoked"), "{e}");
    }

    #[test]
    fn a_wip_without_an_account_declares_nothing() {
        let (_d, f) = file("[[wip]]\nrepo = 'acme/lamp'\nclone = '/x'\nbranch = 'wip/x'\ndir = '/x/cake'\n");
        assert_eq!(declared("acme/lamp", &f).unwrap(), None);
    }
}
