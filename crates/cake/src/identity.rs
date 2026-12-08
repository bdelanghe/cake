//! Which GitHub account cake acts as for a repository, and the token it acts with.
//!
//! The account is declared in a targets file (the `[[wip]]` format `cake watch`, `cake where` and
//! `cake serve ui` read), never taken from the caller's shell:
//!
//! ```toml
//! [[bakehouse]]
//! owner = "acme"
//! gh_user = "dana"                                  # every acme/* repository acts as dana
//! gh_token = "op://Fleet/github-dana/credential"    # optional: where dana's token is kept
//!
//! [[wip]]
//! repo = "acme/lamp"
//! gh_user = "lamp-bot"                              # this one repository acts as lamp-bot
//! ```
//!
//! A `[[wip]]` that names the repository decides; else its owner's `[[bakehouse]]`. With an account
//! declared, cake gets that account's token from a secret store itself, in this order:
//!
//! 1. `gh_token`, a 1Password reference read with `op read` as a service account (the service
//!    account's own token comes from the 0600 file `$CAKE_OP_TOKEN_FILE`, else
//!    `$CREDENTIALS_DIRECTORY/op-service-account-token`, and is set in op's environment alone).
//!    When it is declared it is the only store: a failed read stops the run.
//! 2. else gh's keyring: `gh auth token --user <account>` (the OS keychain; the active gh account
//!    is never switched and does not matter).
//! 3. else a `GH_TOKEN` of the caller's that GitHub says is the declared account's.
//!
//! Before anything is sent, GitHub is asked whose the token is (`GET /user`); a token that is not
//! the declared account's is refused. A `GH_TOKEN` (or `GITHUB_TOKEN`) in the caller's environment
//! is never needed: when one is set, cake says whose it is, and refuses if that is not the declared
//! account. The token goes to `gh` in its environment only: it is never an argument, never printed,
//! never logged and never written to a file.
//!
//! With no account declared nothing changes: gh's own active account (or `GH_TOKEN`) decides, and
//! `cake where` says so.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// A token. It has no `Display`, and its `Debug` shows nothing of it.
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Secret(s.into())
    }
    /// The token itself: for a child's environment, nowhere else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// The account a targets file declares for a repository (or an owner).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Declared {
    /// the GitHub login cake acts as
    pub account: String,
    /// the 1Password reference of its token, when one is declared (else gh's keyring)
    pub token_ref: Option<String>,
    /// what declared it, e.g. `[[bakehouse]] owner = "acme" in /x/targets.toml`
    pub by: String,
}

impl Declared {
    /// The store the token comes from, in words (no token, nothing read).
    pub fn store(&self) -> String {
        match &self.token_ref {
            Some(r) => format!("1Password, {r}"),
            None => "gh's keyring".to_string(),
        }
    }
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
    #[serde(default)]
    gh_token: Option<String>,
}

/// The account declared for `target` (`owner/name`, or an owner alone) by the first of `files`
/// that declares one: a `[[wip]]` naming the repository, else its owner's `[[bakehouse]]`. A file
/// that cannot be read or parsed is an error (acting as an undeclared account is worse than not
/// acting).
pub fn declared(target: &str, files: &[PathBuf]) -> Result<Option<Declared>> {
    let owner = target.split('/').next().unwrap_or("");
    for f in files {
        let text = std::fs::read_to_string(f)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let t: File = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("targets file {}: {e}", f.display()))?;
        let found = |rows: &[Row], table: &str, key: &str, want: &str| {
            rows.iter().find_map(|r| {
                let named = if key == "repo" { &r.repo } else { &r.owner };
                let account = r.gh_user.as_deref().filter(|a| !a.is_empty())?;
                (named.as_deref() == Some(want)).then(|| Declared {
                    account: account.to_string(),
                    token_ref: r.gh_token.clone().filter(|t| !t.is_empty()),
                    by: format!("[[{table}]] {key} = \"{want}\" in {}", f.display()),
                })
            })
        };
        let hit = found(&t.wips, "wip", "repo", target)
            .or_else(|| found(&t.bakehouses, "bakehouse", "owner", owner));
        if hit.is_some() {
            return Ok(hit);
        }
    }
    Ok(None)
}

/// Where a token can come from, and how GitHub is asked whose a token is. The real ones are
/// [`Machine`]; the tests have their own.
pub trait Sources {
    /// the caller's `GH_TOKEN`, else `GITHUB_TOKEN`, when one is set
    fn env(&self) -> Option<Secret>;
    /// the secret at a 1Password reference
    fn op(&self, reference: &str) -> Result<Secret>;
    /// gh's keyring token for a login, when gh is logged in as it
    fn keyring(&self, account: &str) -> Option<Secret>;
    /// the login GitHub gives for a token (`GET /user`)
    fn login(&self, token: &Secret) -> Result<String>;
}

/// The token cake acts with for one target, and what to say about it.
#[derive(Debug)]
pub struct Acting {
    pub account: String,
    pub token: Secret,
    /// where the token came from, in words
    pub source: String,
    /// what was found in the caller's environment, when a token was set there
    pub env_note: Option<String>,
}

impl Acting {
    /// One line for stderr: the target, the account, who declared it and where the token is from.
    pub fn line(&self, target: &str, by: &str) -> String {
        let mut s = format!(
            "github: {target} as {} ({by}; token from {})",
            self.account, self.source
        );
        if let Some(n) = &self.env_note {
            s += &format!("; {n}");
        }
        s
    }
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The token for the declared account, in the module's order, or the reason nothing is sent.
pub fn resolve(target: &str, d: &Declared, s: &dyn Sources) -> Result<Acting> {
    let want = d.account.as_str();
    // a token in the caller's environment: say whose it is; never act as another account with it
    let env = s.env();
    let mut env_note = None;
    if let Some(t) = &env {
        let who = s.login(t).map_err(|e| {
            anyhow::anyhow!(
                "GH_TOKEN is set and GitHub does not say whose it is ({e}); {target} is declared to act as {want} ({}); unset GH_TOKEN (cake gets {want}'s token itself); nothing was sent",
                d.by
            )
        })?;
        if !same(&who, want) {
            bail!(
                "GH_TOKEN is set and acts as {who}; {target} is declared to act as {want} ({}); unset GH_TOKEN (cake gets {want}'s token itself); nothing was sent",
                d.by
            );
        }
        env_note = Some(format!(
            "GH_TOKEN is set and is {who}'s, the declared account (cake does not need it)"
        ));
    }
    let (token, source) = if let Some(r) = &d.token_ref {
        (
            s.op(r)
                .with_context(|| format!("{want}'s token ({r}); nothing was sent"))?,
            format!("1Password, {r}"),
        )
    } else if let Some(t) = s.keyring(want) {
        (t, "gh's keyring".to_string())
    } else if let Some(t) = env {
        // already known to be the declared account's
        (t, "the caller's GH_TOKEN".to_string())
    } else {
        bail!(
            "no token for {want}, the account {target} is declared to act as ({}): gh's keyring has no login {want} and no gh_token is declared; nothing was sent",
            d.by
        );
    };
    // the store's label is not proof: GitHub says whose the token is
    if source != "the caller's GH_TOKEN" {
        let who = s
            .login(&token)
            .with_context(|| format!("asking GitHub whose the token from {source} is"))?;
        if !same(&who, want) {
            bail!(
                "the token from {source} acts as {who}, not {want}, the account {target} is declared to act as ({}); nothing was sent",
                d.by
            );
        }
    }
    Ok(Acting {
        account: want.to_string(),
        token,
        source,
        env_note,
    })
}

/// The real sources: this process's environment, `op`, and `gh` (`$CAKE_OP`, `$CAKE_GH`).
pub struct Machine;

fn program(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_string())
}

/// A command's stdout, trimmed, when it succeeds and prints something. Its stderr is dropped: an
/// error text may quote what it was given.
fn out(c: &mut Command) -> Option<String> {
    let o = c
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !s.is_empty()).then_some(s)
}

/// The service account's token file, held to what the fleet's other op readers hold it to: a
/// regular file (not a link), mode 0600.
fn service_account_file() -> Result<Option<PathBuf>> {
    let f = match std::env::var_os("CAKE_OP_TOKEN_FILE").filter(|f| !f.is_empty()) {
        Some(f) => PathBuf::from(f),
        None => match std::env::var_os("CREDENTIALS_DIRECTORY").filter(|d| !d.is_empty()) {
            Some(d) => {
                let f = PathBuf::from(d).join("op-service-account-token");
                if !f.exists() {
                    return Ok(None);
                }
                f
            }
            None => return Ok(None),
        },
    };
    let m = std::fs::symlink_metadata(&f)
        .map_err(|e| anyhow::anyhow!("the service-account token file {}: {e}", f.display()))?;
    if !m.is_file() {
        bail!(
            "the service-account token file {} is not a regular file",
            f.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // a systemd credential is 0400 in a directory only the unit can enter
        if m.permissions().mode() & 0o077 != 0 {
            bail!(
                "the service-account token file {} is readable by others (want mode 0600)",
                f.display()
            );
        }
    }
    Ok(Some(f))
}

/// Stop the daemon `op` left under its private temp directory (op starts one even with the cache
/// off, and it outlives the read): by its pid file, and only if that pid is still an `op daemon`.
fn stop_op_daemon(tmp: &Path) {
    let Ok(dirs) = std::fs::read_dir(tmp) else {
        return;
    };
    for d in dirs.flatten() {
        let Ok(pid) = std::fs::read_to_string(d.path().join("op-daemon.pid")) else {
            continue;
        };
        let pid = pid.trim();
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let is_op = out(Command::new("ps").args(["-o", "command=", "-p", pid]))
            .is_some_and(|c| c.contains("op daemon"));
        if is_op {
            let _ = Command::new("kill").arg(pid).status();
        }
    }
}

impl Sources for Machine {
    fn env(&self) -> Option<Secret> {
        ["GH_TOKEN", "GITHUB_TOKEN"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|t| !t.is_empty()))
            .map(Secret::new)
    }

    fn op(&self, reference: &str) -> Result<Secret> {
        if !reference.starts_with("op://") {
            bail!("gh_token takes a 1Password reference (op://vault/item/field)");
        }
        let file = service_account_file()?;
        if file.is_none() && std::env::var_os("OP_SERVICE_ACCOUNT_TOKEN").is_none() {
            bail!(
                "no 1Password service account: set CAKE_OP_TOKEN_FILE to its token file (mode 0600), or run with the systemd credential op-service-account-token"
            );
        }
        // op's own state in a private directory that is removed after the read
        let run = std::env::temp_dir().join(format!("cake-op-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&run);
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        let (cfg, tmp) = (run.join("cfg"), run.join("tmp"));
        b.create(&cfg)?;
        b.create(&tmp)?;
        let mut c = Command::new(program("CAKE_OP", "op"));
        c.args(["read", "--cache=false", reference])
            .env("OP_BIOMETRIC_UNLOCK_ENABLED", "false")
            .env("OP_CACHE", "false")
            .env("OP_CONFIG_DIR", &cfg)
            .env("TMPDIR", &tmp);
        if let Some(f) = &file {
            // in op's environment alone
            let t = std::fs::read_to_string(f)
                .map_err(|e| anyhow::anyhow!("the service-account token file {}: {e}", f.display()))?;
            c.env("OP_SERVICE_ACCOUNT_TOKEN", t.trim());
        }
        let got = out(&mut c);
        stop_op_daemon(&tmp);
        let _ = std::fs::remove_dir_all(&run);
        match got {
            Some(t) => Ok(Secret::new(t)),
            None => bail!(
                "op read failed or returned nothing (check the service account's token file, its access to the vault, and that the item and field exist)"
            ),
        }
    }

    fn keyring(&self, account: &str) -> Option<Secret> {
        out(Command::new(program("CAKE_GH", "gh"))
            .args(["auth", "token", "--hostname", "github.com", "--user", account])
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN"))
        .map(Secret::new)
    }

    fn login(&self, token: &Secret) -> Result<String> {
        out(Command::new(program("CAKE_GH", "gh"))
            .args(["api", "user", "--jq", ".login"])
            .env("GH_TOKEN", token.expose())
            .env_remove("GITHUB_TOKEN"))
        .ok_or_else(|| anyhow::anyhow!("GET /user gave no login"))
    }
}

/// The helper git asks for GitHub's credentials: it answers a `get` from its environment and
/// stores nothing. The token is in `CAKE_GIT_TOKEN`, never in the helper's text.
const GIT_HELPER: &str = "!f() { test \"$1\" = get && printf 'username=x-access-token\\npassword=%s\\n' \"$CAKE_GIT_TOKEN\"; }; f";

/// git's GitHub auth for one child, as environment alone (git's `GIT_CONFIG_COUNT` config, after
/// the `already` entries the caller's environment holds): for `https://github.com` every other
/// credential helper is dropped and [`GIT_HELPER`] answers with the token; a GitHub ssh remote is
/// reached over https, so no ssh key decides who pushes; git never prompts. No other host is given
/// the token, and nothing is written to a file or an argument.
pub fn git_env(token: &Secret, already: usize) -> Vec<(String, String)> {
    let config = [
        ("credential.https://github.com.helper", ""),
        ("credential.https://github.com.helper", GIT_HELPER),
        ("url.https://github.com/.insteadOf", "git@github.com:"),
        ("url.https://github.com/.insteadOf", "ssh://git@github.com/"),
    ];
    let mut env = vec![
        ("CAKE_GIT_TOKEN".to_string(), token.expose().to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
        (
            "GIT_CONFIG_COUNT".to_string(),
            (already + config.len()).to_string(),
        ),
    ];
    for (i, (k, v)) in config.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{}", already + i), k.to_string()));
        env.push((format!("GIT_CONFIG_VALUE_{}", already + i), v.to_string()));
    }
    env
}

static FILES: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();

/// The targets files this process reads declarations from (set once, by `main`).
pub fn use_files(files: Vec<PathBuf>) {
    let _ = FILES.set(files);
}

/// The environment a `git fetch`, `push` or `ls-remote` for `repo` runs with: [`git_env`] with the
/// declared account's token, resolved once per repository and said on stderr; empty when no
/// account is declared (git's own credential helper and ssh keys decide, as before). A declared
/// account whose token cannot be had is an error: nothing is pushed as someone else.
pub fn git_auth(repo: &str) -> Result<Vec<(String, String)>> {
    type Seen = Vec<(String, Vec<(String, String)>)>;
    static SEEN: std::sync::Mutex<Seen> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, env)) = seen.iter().find(|(r, _)| r == repo) {
        return Ok(env.clone());
    }
    let none: &[PathBuf] = &[];
    let env = match declared(repo, FILES.get().map_or(none, Vec::as_slice))? {
        Some(d) => {
            let acting = resolve(repo, &d, &Machine)?;
            eprintln!("{}; git fetches and pushes as it too", acting.line(repo, &d.by));
            let already = std::env::var("GIT_CONFIG_COUNT")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            git_env(&acting.token, already)
        }
        None => Vec::new(),
    };
    seen.push((repo.to_string(), env.clone()));
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// git itself, given `git_env`: the helper answers for github.com with the token from the
    /// environment, a GitHub ssh address becomes https, and another host gets nothing.
    #[test]
    fn git_is_given_the_token_for_github_alone_and_only_in_its_environment() {
        let env = git_env(&Secret::new("tok-dana-keyring"), 0);
        // the token is one variable's value and in no config key or value
        assert!(
            env.iter()
                .all(|(k, v)| (k == "CAKE_GIT_TOKEN") == v.contains("tok-dana")),
            "{:?}",
            env.iter().map(|(k, _)| k).collect::<Vec<_>>()
        );
        let d = tempfile::tempdir().unwrap();
        let git = |args: &[&str], stdin: &str| {
            use std::io::Write;
            let mut c = Command::new("git")
                .current_dir(d.path())
                .args(args)
                .env("HOME", d.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("XDG_CONFIG_HOME", d.path())
                .env_remove("GIT_ASKPASS")
                .env_remove("SSH_ASKPASS")
                .envs(env.iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
            String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap()
        };
        let got = git(&["credential", "fill"], "protocol=https\nhost=github.com\n\n");
        assert!(
            got.contains("username=x-access-token\n") && got.contains("password=tok-dana-keyring\n"),
            "github.com is answered"
        );
        let got = git(&["credential", "fill"], "protocol=https\nhost=example.com\n\n");
        assert!(!got.contains("tok-dana"), "another host is not given the token");
        for ssh in ["git@github.com:acme/lamp.git", "ssh://git@github.com/acme/lamp.git"] {
            let url = git(&["ls-remote", "--get-url", ssh], "");
            assert_eq!(url.trim(), "https://github.com/acme/lamp.git");
        }
        // entries the caller already had are kept: cake's come after them
        let env = git_env(&Secret::new("t"), 2);
        assert!(env.contains(&("GIT_CONFIG_COUNT".to_string(), "6".to_string())));
        assert!(env.iter().any(|(k, _)| k == "GIT_CONFIG_KEY_2"));
        assert!(!env.iter().any(|(k, _)| k == "GIT_CONFIG_KEY_0"));
    }

    const TARGETS: &str = r#"
[[wip]]
repo = "acme/lamp"
clone = "/x/lamp"
branch = "wip/dana"
dir = "/x/cake/lamp"
gh_user = "lamp-bot"

[[wip]]
repo = "acme/desk"
clone = "/x/desk"
branch = "wip/dana"
dir = "/x/cake/desk"

[[bakehouse]]
owner = "acme"
gh_user = "dana"
gh_token = "op://Fleet/github-dana/credential"

[[bakehouse]]
owner = "widgets-co"
"#;

    fn targets(text: &str) -> (tempfile::TempDir, Vec<PathBuf>) {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("targets.toml");
        std::fs::write(&f, text).unwrap();
        (d, vec![f])
    }

    #[test]
    fn a_wip_that_names_the_repository_decides_else_its_owners_bakehouse() {
        let (_d, files) = targets(TARGETS);
        let lamp = declared("acme/lamp", &files).unwrap().unwrap();
        assert_eq!(lamp.account, "lamp-bot");
        assert_eq!(lamp.token_ref, None);
        assert!(lamp.by.starts_with("[[wip]] repo = \"acme/lamp\" in "), "{}", lamp.by);
        assert_eq!(lamp.store(), "gh's keyring");
        // a [[wip]] with no gh_user leaves it to the owner, as does a repository no [[wip]] names
        for t in ["acme/desk", "acme/other", "acme"] {
            let d = declared(t, &files).unwrap().unwrap();
            assert_eq!(d.account, "dana", "{t}");
            assert_eq!(d.token_ref.as_deref(), Some("op://Fleet/github-dana/credential"));
            assert!(d.by.starts_with("[[bakehouse]] owner = \"acme\" in "), "{}", d.by);
        }
        // a bakehouse without gh_user, and an owner no file names, declare nothing
        assert_eq!(declared("widgets-co/x", &files).unwrap(), None);
        assert_eq!(declared("elsewhere/x", &files).unwrap(), None);
        assert_eq!(declared("acme/lamp", &[]).unwrap(), None);
    }

    #[test]
    fn the_first_targets_file_that_declares_wins_and_an_unreadable_one_is_an_error() {
        let (_a, mut files) = targets("[[bakehouse]]\nowner = \"acme\"\n");
        let (_b, second) = targets("[[bakehouse]]\nowner = \"acme\"\ngh_user = \"second\"\n");
        let (_c, third) = targets("[[bakehouse]]\nowner = \"acme\"\ngh_user = \"third\"\n");
        files.extend(second);
        files.extend(third);
        assert_eq!(declared("acme/x", &files).unwrap().unwrap().account, "second");
        files.insert(0, PathBuf::from("/nonexistent/targets.toml"));
        assert!(declared("acme/x", &files).is_err());
    }

    /// Sources with a fixed answer each; `asked` records every source that was read, in order.
    #[derive(Default)]
    struct Fake {
        env: Option<&'static str>,
        op: Option<&'static str>,
        keyring: Option<&'static str>,
        asked: RefCell<Vec<String>>,
    }

    impl Sources for Fake {
        fn env(&self) -> Option<Secret> {
            self.asked.borrow_mut().push("env".into());
            self.env.map(Secret::new)
        }
        fn op(&self, reference: &str) -> Result<Secret> {
            self.asked.borrow_mut().push(format!("op {reference}"));
            self.op
                .map(Secret::new)
                .ok_or_else(|| anyhow::anyhow!("op read failed"))
        }
        fn keyring(&self, account: &str) -> Option<Secret> {
            self.asked.borrow_mut().push(format!("keyring {account}"));
            self.keyring.map(Secret::new)
        }
        /// a token `tok-<login>-…` is that login's; any other is nobody's
        fn login(&self, token: &Secret) -> Result<String> {
            self.asked.borrow_mut().push("login".into());
            match token.expose().split('-').collect::<Vec<_>>()[..] {
                ["tok", login, ..] => Ok(login.to_string()),
                _ => bail!("401"),
            }
        }
    }

    fn dana(token_ref: Option<&str>) -> Declared {
        Declared {
            account: "dana".into(),
            token_ref: token_ref.map(str::to_string),
            by: "[[bakehouse]] owner = \"acme\" in /x/targets.toml".into(),
        }
    }

    const REF: &str = "op://Fleet/github-dana/credential";

    #[test]
    fn a_declared_reference_is_read_first_and_the_keyring_is_not_asked() {
        let s = Fake {
            op: Some("tok-dana-op"),
            keyring: Some("tok-dana-keyring"),
            ..Fake::default()
        };
        let a = resolve("acme/lamp", &dana(Some(REF)), &s).unwrap();
        assert_eq!(a.token.expose(), "tok-dana-op");
        assert_eq!(a.source, format!("1Password, {REF}"));
        assert_eq!(a.env_note, None);
        assert_eq!(s.asked.borrow().join(", "), format!("env, op {REF}, login"));
    }

    #[test]
    fn a_declared_reference_that_cannot_be_read_stops_the_run_with_no_fallback() {
        let s = Fake {
            keyring: Some("tok-dana-keyring"),
            env: Some("tok-dana-env"),
            ..Fake::default()
        };
        let e = format!("{:#}", resolve("acme/lamp", &dana(Some(REF)), &s).unwrap_err());
        assert!(e.contains("nothing was sent") && e.contains(REF), "{e}");
        assert!(!s.asked.borrow().iter().any(|a| a.starts_with("keyring")));
    }

    #[test]
    fn with_no_reference_the_keyring_is_read_and_then_a_matching_env_token() {
        let s = Fake {
            keyring: Some("tok-dana-keyring"),
            env: Some("tok-dana-env"),
            ..Fake::default()
        };
        let a = resolve("acme/lamp", &dana(None), &s).unwrap();
        assert_eq!(a.token.expose(), "tok-dana-keyring");
        assert_eq!(a.source, "gh's keyring");
        assert!(a.env_note.as_deref().unwrap().contains("is dana's, the declared account"));
        // no keyring login: the caller's token, already known to be the declared account's
        let s = Fake {
            env: Some("tok-dana-env"),
            ..Fake::default()
        };
        let a = resolve("acme/lamp", &dana(None), &s).unwrap();
        assert_eq!(a.token.expose(), "tok-dana-env");
        assert_eq!(a.source, "the caller's GH_TOKEN");
        assert_eq!(s.asked.borrow().join(", "), "env, login, keyring dana");
        // nothing anywhere
        let e = resolve("acme/lamp", &dana(None), &Fake::default())
            .unwrap_err()
            .to_string();
        assert!(e.contains("no token for dana") && e.contains("nothing was sent"), "{e}");
    }

    #[test]
    fn an_env_token_of_another_account_is_refused_before_any_store_is_read() {
        let s = Fake {
            env: Some("tok-mallory-env"),
            op: Some("tok-dana-op"),
            keyring: Some("tok-dana-keyring"),
            ..Fake::default()
        };
        for d in [dana(None), dana(Some(REF))] {
            let e = resolve("acme/lamp", &d, &s).unwrap_err().to_string();
            assert!(
                e.contains("GH_TOKEN is set and acts as mallory")
                    && e.contains("declared to act as dana")
                    && e.contains("nothing was sent"),
                "{e}"
            );
            assert!(!e.contains("tok-"), "{e}");
        }
        assert!(s.asked.borrow().iter().all(|a| a == "env" || a == "login"));
        // one GitHub will not name is refused too
        let s = Fake {
            env: Some("opaque"),
            keyring: Some("tok-dana-keyring"),
            ..Fake::default()
        };
        let e = resolve("acme/lamp", &dana(None), &s).unwrap_err().to_string();
        assert!(e.contains("does not say whose it is") && !e.contains("opaque"), "{e}");
    }

    #[test]
    fn a_stores_token_that_is_another_accounts_is_refused() {
        let s = Fake {
            keyring: Some("tok-mallory-keyring"),
            ..Fake::default()
        };
        let e = resolve("acme/lamp", &dana(None), &s).unwrap_err().to_string();
        assert!(
            e.contains("the token from gh's keyring acts as mallory, not dana")
                && e.contains("nothing was sent"),
            "{e}"
        );
        assert!(!e.contains("tok-"), "{e}");
    }

    #[test]
    fn a_login_is_compared_without_case_and_no_token_shows_in_what_is_printed() {
        let s = Fake {
            keyring: Some("tok-Dana-keyring"),
            env: Some("tok-DANA-env"),
            ..Fake::default()
        };
        let a = resolve("acme/lamp", &dana(None), &s).unwrap();
        let line = a.line("acme/lamp", &dana(None).by);
        assert_eq!(
            line,
            "github: acme/lamp as dana ([[bakehouse]] owner = \"acme\" in /x/targets.toml; token from gh's keyring); GH_TOKEN is set and is DANA's, the declared account (cake does not need it)"
        );
        let shown = format!("{a:?} {line}");
        assert!(shown.contains("Secret(***)") && !shown.contains("tok-"), "{shown}");
    }
}
