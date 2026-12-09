//! `cake shop --targets T`: a shop snapshot for every bakehouse the targets file names, each as
//! its own `cake shop --owner <owner> --out <dir>/shop-<owner>.json` run.
//!
//! The bakehouses are the owners of the `[[wip]]` targets (what `cake serve ui` shows) and any
//! `[[bakehouse]]` table, which also sets that owner's policy:
//!
//! ```toml
//! [[bakehouse]]
//! owner = "acme"
//! gh_user = "acme-reader"   # read with this gh login's token (GH_TOKEN from `gh auth token --user`)
//! no_forks = true
//! no_mirrors = true
//! recent_days = 21
//! branch = "wip/dana"
//! ```
//!
//! A run with `gh_user` is started through `sh`, which sets `GH_TOKEN` from `gh auth token --user
//! <gh_user>` for that run alone: cake itself never reads, holds or prints the token, and the
//! active gh account is never switched. The wip branch and the PR author stay the active login's
//! (`--as`), whichever token reads.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
pub struct File {
    #[serde(rename = "wip", default)]
    pub wips: Vec<WipRepo>,
    #[serde(rename = "bakehouse", default)]
    pub bakehouses: Vec<Bakehouse>,
}

#[derive(Debug, Deserialize)]
pub struct WipRepo {
    pub repo: String,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bakehouse {
    pub owner: String,
    #[serde(default)]
    pub gh_user: Option<String>,
    #[serde(default)]
    pub no_forks: bool,
    #[serde(default)]
    pub no_mirrors: bool,
    #[serde(default)]
    pub recent_days: Option<u64>,
    #[serde(default)]
    pub branch: Option<String>,
}

/// Every bakehouse of the file, in order: the `[[bakehouse]]` tables, then each other owner of a
/// `[[wip]]` target with the default policy. A bakehouse without a `branch` takes the branch of
/// its owner's first target, if any.
pub fn bakehouses(f: &File) -> Vec<Bakehouse> {
    let mut out: Vec<Bakehouse> = f.bakehouses.clone();
    for w in &f.wips {
        let Some(owner) = w.repo.split('/').next().filter(|o| !o.is_empty()) else {
            continue;
        };
        if !out.iter().any(|b| b.owner == owner) {
            out.push(Bakehouse {
                owner: owner.to_string(),
                ..Bakehouse::default()
            });
        }
    }
    for b in &mut out {
        if b.branch.is_none() {
            b.branch = f
                .wips
                .iter()
                .find(|w| w.repo.split('/').next() == Some(b.owner.as_str()))
                .and_then(|w| w.branch.clone());
        }
    }
    out
}

/// The `cake shop` arguments for one bakehouse.
pub fn shop_args(b: &Bakehouse, login: &str, out: &Path, github: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "shop".into(),
        "--owner".into(),
        b.owner.clone(),
        "--as".into(),
        login.into(),
        "--branch".into(),
        b.branch.clone().unwrap_or_else(|| format!("wip/{login}")),
        "--out".into(),
        out.join(format!("shop-{}.json", b.owner))
            .display()
            .to_string(),
        "--github".into(),
        github.into(),
    ];
    if b.no_forks {
        a.push("--no-forks".into());
    }
    if b.no_mirrors {
        a.push("--no-mirrors".into());
    }
    if let Some(d) = b.recent_days {
        a.extend(["--recent-days".into(), d.to_string()]);
    }
    a
}

/// The `sh` script that runs `"$@"` with `GH_TOKEN` from `gh auth token --user "$0"` (`$CAKE_GH`,
/// default `gh`, as the client runs); a failed token lookup fails the run without starting it.
pub const WITH_TOKEN: &str = "t=$(\"${CAKE_GH:-gh}\" auth token --user \"$0\") || exit 1; GH_TOKEN=$t; export GH_TOKEN; exec \"$@\"";

/// Runs one `cake shop` per bakehouse of `targets` into `out` (default: the targets file's
/// directory, where `cake serve ui` looks). Every bakehouse is tried; the ones that failed are
/// named in the error.
pub fn run(
    cake: &Path,
    targets: &Path,
    out: Option<PathBuf>,
    login: &str,
    github: &str,
) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(targets).with_context(|| targets.display().to_string())?;
    let f: File = toml::from_str(&text).with_context(|| targets.display().to_string())?;
    let dir = out.unwrap_or_else(|| targets.parent().map(Path::to_path_buf).unwrap_or_default());
    let mut done = vec![];
    let mut failed = vec![];
    for b in bakehouses(&f) {
        let args = shop_args(&b, login, &dir, github);
        let status = match &b.gh_user {
            Some(u) => std::process::Command::new("sh")
                .arg("-c")
                .arg(WITH_TOKEN)
                .arg(u)
                .arg(cake)
                .args(&args)
                .status(),
            None => std::process::Command::new(cake).args(&args).status(),
        };
        match status {
            Ok(s) if s.success() => done.push(b.owner),
            _ => failed.push(b.owner),
        }
    }
    if !failed.is_empty() {
        bail!(
            "cake shop failed for {} (wrote {})",
            failed.join(", "),
            if done.is_empty() {
                "none".to_string()
            } else {
                done.join(", ")
            }
        );
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGETS: &str = r#"
[[wip]]
repo = "acme/lamp"
clone = "/x/lamp"
branch = "wip/dana"

[[wip]]
repo = "dana/cake"
clone = "/x/cake"
branch = "wip/dana"

[[bakehouse]]
owner = "acme"
gh_user = "acme-reader"

[[bakehouse]]
owner = "dana"
no_forks = true
no_mirrors = true

[[bakehouse]]
owner = "widgets-co"
recent_days = 21
"#;

    #[test]
    fn every_target_owner_and_every_bakehouse_table_gets_one_snapshot() {
        let f: File = toml::from_str(TARGETS).unwrap();
        let b = bakehouses(&f);
        let owners: Vec<&str> = b.iter().map(|b| b.owner.as_str()).collect();
        assert_eq!(owners, ["acme", "dana", "widgets-co"]);
        // a bakehouse takes its owner's target branch; one with no target has none
        assert_eq!(b[0].branch.as_deref(), Some("wip/dana"));
        assert_eq!(b[2].branch, None);
        // a target owner with no table gets the default policy
        let f: File = toml::from_str("[[wip]]\nrepo = \"acme/x\"\n").unwrap();
        assert_eq!(
            bakehouses(&f),
            [Bakehouse {
                owner: "acme".into(),
                ..Bakehouse::default()
            }]
        );
    }

    #[test]
    fn a_bakehouse_policy_becomes_shop_flags_and_the_wip_stays_the_active_logins() {
        let f: File = toml::from_str(TARGETS).unwrap();
        let b = bakehouses(&f);
        let dir = Path::new("/srv/cake");
        assert_eq!(
            shop_args(&b[1], "dana", dir, "gh"),
            [
                "shop",
                "--owner",
                "dana",
                "--as",
                "dana",
                "--branch",
                "wip/dana",
                "--out",
                "/srv/cake/shop-dana.json",
                "--github",
                "gh",
                "--no-forks",
                "--no-mirrors"
            ]
        );
        let a = shop_args(&b[2], "dana", dir, "gh");
        assert!(
            a.windows(2)
                .any(|w| w[0] == "--branch" && w[1] == "wip/dana")
        );
        assert!(a.ends_with(&["--recent-days".to_string(), "21".to_string()]));
    }

    #[test]
    fn an_unknown_bakehouse_key_is_refused() {
        assert!(toml::from_str::<File>("[[bakehouse]]\nowner = \"x\"\nmirror = false\n").is_err());
    }

    #[test]
    fn the_token_wrapper_runs_the_command_with_the_named_users_token_and_stops_when_there_is_none()
    {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        std::fs::write(
            &gh,
            "#!/bin/sh\n[ \"$1 $2 $3 $4\" = \"auth token --user acme-reader\" ] && echo tok-$4\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = |user: &str| {
            std::process::Command::new("sh")
                .args([
                    "-c",
                    WITH_TOKEN,
                    user,
                    "sh",
                    "-c",
                    "printf %s \"$GH_TOKEN\"",
                ])
                .env("CAKE_GH", &gh)
                .env_remove("GH_TOKEN")
                .output()
                .unwrap()
        };
        let ok = run("acme-reader");
        assert!(ok.status.success());
        assert_eq!(String::from_utf8_lossy(&ok.stdout), "tok-acme-reader");
        assert!(!run("someone-else").status.success());
    }
}
