//! Which forge cake talks to. This is the one place that names them: `cake` itself depends on
//! `cake_forge::Forge` only, and asks here for the implementation.

use anyhow::{Result, bail};
use cake_forge::Forge;

/// What `select` is told.
#[derive(Debug, Default, Clone)]
pub struct Choice<'a> {
    /// `--forge`
    pub forge: Option<&'a str>,
    /// the remote's URL, to infer the forge from when nothing names it
    pub remote_url: Option<&'a str>,
    /// `--github`'s value: `api`/`gh` (the proxy at `github_api` or `CAKE_GITHUB_API`), or a proxy
    /// URL used as given
    pub github: &'a str,
    /// `--github-api`
    pub github_api: Option<&'a str>,
    /// `--gitlab-api`: the proxy (else `CAKE_GITLAB_API`)
    pub gitlab_api: Option<&'a str>,
}

/// The forge a remote URL names by its host (`gitlab` in it: GitLab, `github`: GitHub), if it does.
pub fn infer(remote_url: &str) -> Option<&'static str> {
    let rest = remote_url.split("://").last().unwrap_or(remote_url);
    let host = rest
        .split(['/', ':'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.contains("gitlab") {
        Some("gitlab")
    } else if host.contains("github") {
        Some("github")
    } else {
        None
    }
}

/// The forge named by `--forge`, else `CAKE_FORGE`, else the remote's host, else GitHub (as before
/// `--forge` existed).
pub fn select(c: &Choice) -> Result<Box<dyn Forge>> {
    let env = std::env::var("CAKE_FORGE").ok();
    let inferred = c.remote_url.and_then(infer);
    let name = c
        .forge
        .or(env.as_deref())
        .filter(|f| !f.is_empty())
        .or(inferred)
        .unwrap_or("github");
    match name {
        "github" => Ok(Box::new(cake_gh::forge::Github::new(c.github, c.github_api))),
        "gitlab" => Ok(Box::new(cake_gitlab::Gitlab::new(c.gitlab_api))),
        other => bail!("--forge {other}: no such forge (github, gitlab)"),
    }
}
