//! Which forge cake talks to. This is the one place that names them: `cake` itself depends on
//! `cake_forge::Forge` only, and asks here for the implementation.

use anyhow::{Result, bail};
use cake_forge::Forge;

/// The forge named `forge` (`github`), else the environment's `CAKE_FORGE`, else GitHub (as before
/// `--forge` existed). `spec` is `--github`'s value and `api` is `--github-api`: for GitHub,
/// `api`/`gh` mean the proxy at `api` or `CAKE_GITHUB_API`, and a proxy URL is used as given.
pub fn select(forge: Option<&str>, spec: &str, api: Option<&str>) -> Result<Box<dyn Forge>> {
    let env = std::env::var("CAKE_FORGE").ok();
    match forge.or(env.as_deref()).filter(|f| !f.is_empty()).unwrap_or("github") {
        "github" => Ok(Box::new(cake_gh::forge::Github::new(spec, api))),
        other => bail!("--forge {other}: no such forge (github)"),
    }
}
