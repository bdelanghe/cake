use std::{collections::BTreeSet, fs, path::Path};

use anyhow::{Context, Result, ensure};
use cake_core::{absorb, tidy};
use serde_json::{Value, json};

pub fn absorb(
    repo: &Path,
    recipe: &Path,
    destination: Option<&Path>,
    apply: bool,
    json: bool,
) -> Result<()> {
    let repo = gix::open(repo)?;
    let recipe: absorb::Recipe = toml::from_str(&fs::read_to_string(recipe)?)?;
    let dest = destination.map(gix::open).transpose()?;
    let report = absorb::run(&repo, recipe, dest.as_ref(), apply)?;
    if json {
        cake_core::redacted_println!("{}", serde_json::to_string(&report)?);
    } else {
        cake_core::redacted_println!("{} at {}", report.batter, report.base);
        for (reference, status) in report.sources {
            cake_core::redacted_println!("{reference}: {status}");
        }
        for path in report.paths {
            cake_core::redacted_println!("  {path}");
        }
        cake_core::redacted_println!("tree {}", report.tree);
        match report.commit {
            Some(commit) => cake_core::redacted_println!("commit {commit}"),
            None => cake_core::redacted_println!("dry run; pass --apply to write the commit"),
        }
    }
    Ok(())
}

/// Asked fresh: what tidy deletes stands on these lists (the open pull requests, the branches),
/// so a hub's stale fallback is an error, never a list.
fn github_list(github: &str, endpoint: &str) -> Result<Vec<Value>> {
    let client = cake_gh::client::Client::ambient(github).require_fresh();
    let mut get = |path: &str| {
        let request = cake_gh::Request {
            method: "GET".into(),
            path: path.into(),
            body: Value::Null,
            slice: None,
        };
        let (status, response) = client.send(&request)?;
        ensure!(status == 200, "GET {path}: {status}");
        Ok(response)
    };
    cake_gh::read::get_all(&mut get, endpoint, None)
}

pub fn tidy(repo: &Path, args: &[String], json_output: bool) -> Result<()> {
    let repo = gix::open(repo)?;
    let arg = |flag| crate::cli::arg(args, flag, "");
    let owner = arg("--owner");
    ensure!(
        !owner.is_empty() && !owner.contains('/'),
        "--owner needs a GitHub login"
    );
    let wip = format!("wip/{owner}");
    let email = arg("--owner-email");
    let email = if email.is_empty() {
        repo.committer()
            .context("configure the Git committer or pass --owner-email")??
            .email
            .to_string()
    } else {
        email
    };
    let bundle = arg("--bundle");
    let apply = args.iter().any(|a| a == "--apply");
    let github = crate::cli::arg(args, "--github", "gh");
    let remote = arg("--github-repo");
    let inventory = arg("--remote-branches");
    let open_file = arg("--open-pr-heads");
    ensure!(
        inventory.is_empty() || !remote.is_empty(),
        "--remote-branches needs --github-repo"
    );
    ensure!(
        remote.is_empty() || open_file.is_empty(),
        "live GitHub PRs and --open-pr-heads are mutually exclusive"
    );
    ensure!(
        !apply || !remote.is_empty() || !open_file.is_empty(),
        "--apply needs live GitHub PRs or an explicit --open-pr-heads snapshot"
    );
    let proof = tidy::Proof::new(
        &repo,
        &format!("refs/heads/{wip}"),
        (!bundle.is_empty()).then(|| Path::new(&bundle)),
    )?;
    let mut open = BTreeSet::new();
    let mut intents = Vec::new();
    if !remote.is_empty() {
        let remote = cake_sign::repo_name(&remote)?;
        let config = repo.config_snapshot();
        let origin = config
            .string("remote.origin.url")
            .context("repository has no origin URL")?;
        ensure!(
            crate::wip_push::github_name(&origin.to_string()).as_deref() == Some(remote.as_str()),
            "--github-repo must identify this clone's GitHub origin"
        );
        for pr in github_list(&github, &format!("/repos/{remote}/pulls?state=open"))? {
            for side in ["head", "base"] {
                let branch = pr[side]["ref"].as_str().context("missing PR branch")?;
                // Keeping a matching name from a fork is conservative for the local clone.
                open.insert(branch.to_owned());
            }
        }
        if !inventory.is_empty() {
            let owned: BTreeSet<_> = fs::read_to_string(inventory)?
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .map(str::to_owned)
                .collect();
            let default = cake_gh::client::default_branch(&github, &remote)?;
            for branch in github_list(&github, &format!("/repos/{remote}/branches"))? {
                let name = branch["name"]
                    .as_str()
                    .context("missing GitHub branch name")?;
                if !owned.contains(name)
                    || name == "main"
                    || name == wip
                    || name == default
                    || open.contains(name)
                    || branch["protected"].as_bool() != Some(false)
                {
                    continue;
                }
                let tip = branch["commit"]["sha"]
                    .as_str()
                    .context("missing remote branch tip")?;
                let row = proof.classify(
                    name.into(),
                    tip.parse::<gix::ObjectId>().map_err(|e| e.into_error())?,
                    None,
                );
                if row.eligible {
                    intents.push(format!("cake tidy {remote} refs/heads/{name} {tip}"));
                }
            }
        }
    } else if !open_file.is_empty() {
        let heads = fs::read_to_string(&open_file)?;
        open.extend(
            heads
                .lines()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
        );
    } else {
        cake_core::redacted_eprintln!("open PR branches unverified; use --github-repo or --open-pr-heads");
    }
    let rows = tidy::local(&repo, &proof, &email, &wip, &open, apply)?;
    if json_output {
        cake_core::redacted_println!(
            "{}",
            json!({ "applied": apply, "open_prs_checked": !remote.is_empty() || !open_file.is_empty(),
            "local": rows, "orders": intents })
        );
    } else {
        for row in rows {
            let state = match (row.eligible, apply) {
                (true, true) => "deleted locally",
                (true, false) => "candidate",
                (false, _) => "keep",
            };
            cake_core::redacted_println!("{state}: {} {} ({})", row.name, row.tip, row.reason);
        }
        for order in intents {
            cake_core::redacted_println!("# Remote deletion intent, requires Bobby's signature\n{order}");
        }
    }
    Ok(())
}
