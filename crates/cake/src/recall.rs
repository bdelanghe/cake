//! Report pull requests against the current cut. Prepare a pinned order for the signer when asked.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use cake_core::{bake::Baked, cut::Cut, lock, pins::sha256, tree};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{arg, budget, gh_get, valued, wip_push::github_name};

#[derive(serde::Deserialize)]
struct Pull {
    number: u64,
    user: Option<User>,
    head: Head,
}

#[derive(serde::Deserialize)]
struct User {
    login: String,
}

#[derive(serde::Deserialize)]
struct Head {
    #[serde(rename = "ref")]
    branch: String,
    sha: String,
    repo: Option<Repository>,
}

#[derive(serde::Deserialize)]
struct Repository {
    full_name: String,
}

fn author_pulls(pulls: Vec<Value>, author: &str) -> Result<Vec<Pull>> {
    let mut selected = BTreeMap::new();
    for value in pulls {
        let pull: Pull = serde_json::from_value(value).context("reading an open PR")?;
        if pull
            .user
            .as_ref()
            .is_some_and(|user| user.login.eq_ignore_ascii_case(author))
        {
            ensure!(pull.number > 0, "invalid PR number");
            ensure!(
                pull.head.sha.len() == 40 && pull.head.sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "PR #{} has no full head SHA",
                pull.number
            );
            let number = pull.number;
            ensure!(
                selected.insert(number, pull).is_none(),
                "PR #{number} repeated while paging; retry recall"
            );
        }
    }
    Ok(selected.into_values().collect())
}

fn open_pulls(
    client: &cake_gh::client::Client,
    repo: &str,
    author: &str,
    now: u64,
) -> Result<Vec<Pull>> {
    let pools = budget::parse(&gh_get(client, "/rate_limit")?)?;
    let mut rest = pools
        .into_iter()
        .find(|pool| pool.name == "rest")
        .context("GitHub REST budget missing")?;
    // One recall can use at most a quarter of the hourly limit, and cannot spend the owner's reserve.
    let mut pages_left = (rest.limit / 4).max(1);
    let pulls = cake_gh::read::get_all(
        &mut |path| {
            if pages_left == 0
                || budget::verdict(&rest, budget::Caller::Background) != budget::Verdict::Go
            {
                bail!(
                    "recall stopped at the shared GitHub REST budget: {}",
                    budget::line(&rest, budget::Caller::Background, now)
                );
            }
            pages_left -= 1;
            rest.remaining -= 1;
            gh_get(client, path)
        },
        &format!("/repos/{repo}/pulls?state=open&sort=created&direction=asc"),
        None,
    )?;
    ensure!(
        cake_gh::client::stale_since().is_none(),
        "cake hub returned a cached fallback; retry recall with a fresh GitHub read"
    );
    author_pulls(pulls, author)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    BackedSlice,
    BackedWip,
    Stale,
    Unbacked,
}

#[derive(Serialize)]
struct Row<'a> {
    number: u64,
    branch: &'a str,
    head_sha: &'a str,
    status: Status,
    slice: Option<&'a str>,
}

fn report<'a>(
    repo: &str,
    wip: &str,
    slices: &'a [Baked],
    pulls: &'a [Pull],
) -> Result<Vec<Row<'a>>> {
    let mut by_branch = BTreeMap::new();
    for slice in slices {
        ensure!(
            slice.branch != wip && by_branch.insert(slice.branch.as_str(), slice).is_none(),
            "ambiguous cake branch {}",
            slice.branch
        );
    }
    Ok(pulls
        .iter()
        .map(|pull| {
            let branch = pull.head.branch.as_str();
            let mut slice = None;
            let mut status = Status::Unbacked;
            if pull
                .head
                .repo
                .as_ref()
                .is_some_and(|head| head.full_name.eq_ignore_ascii_case(repo))
            {
                if branch == wip {
                    status = Status::BackedWip;
                } else if let Some(planned) = by_branch.get(branch) {
                    slice = Some(planned.slice.as_str());
                    status = if pull.head.sha == planned.commit {
                        Status::BackedSlice
                    } else {
                        Status::Stale
                    };
                }
            }
            Row {
                number: pull.number,
                branch,
                head_sha: &pull.head.sha,
                status,
                slice,
            }
        })
        .collect())
}

fn write_order(
    file: &Path,
    repo: &str,
    author: &str,
    iced: &lock::Lock,
    rows: &[Row<'_>],
    at: u64,
) -> Result<bool> {
    let closes: Vec<_> = rows.iter().filter(|row| matches!(row.status, Status::Stale | Status::Unbacked))
        .map(|row| json!({
            "number": row.number, "branch": row.branch, "head_sha": row.head_sha,
            "comment": row.slice.map_or_else(|| "not backed by a cake slice".into(), |s| format!("Replaced by cake slice {s}.")),
        })).collect();
    if closes.is_empty() {
        return Ok(false);
    }
    // The order signs the complete set of effects, including each expected head and comment.
    let intent = json!({"repo": repo, "author": author, "wip": iced.wip, "base": iced.base,
        "plan_sha256": iced.plan_sha256, "close": closes});
    let hash = sha256(&serde_json::to_string(&intent)?);
    let snapshot = json!({"repo": repo, "at": at, "all": true,
        "order": format!("cake recall {repo} wip {} plan {hash}", iced.wip),
        "comments": closes.iter().map(|pr| format!("# {repo} PR #{} at {}: {}", pr["number"],
            pr["head_sha"].as_str().unwrap_or_default(), pr["comment"].as_str().unwrap_or_default())).collect::<Vec<_>>(),
        "intent": intent});
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, &snapshot)?;
    writeln!(temp)?;
    temp.persist_noclobber(file)
        .with_context(|| format!("writing recall order {}", file.display()))?;
    Ok(true)
}

pub fn run(args: &[String], path: &Path, now: u64, as_json: bool) -> Result<()> {
    for flag in [
        "--github-repo",
        "--author",
        "--wip-branch",
        "--wip",
        "--base",
        "--plan",
        "--lock",
        "--out",
        "--github",
    ] {
        valued(args, flag)?;
        ensure!(
            !args
                .windows(2)
                .any(|w| w[0] == flag && w[1].starts_with("--")),
            "{flag} needs a value"
        );
    }
    let apply = args.iter().any(|a| a == "--apply");
    let out = arg(args, "--out", "");
    ensure!(
        !apply || !out.is_empty(),
        "recall --apply needs --out FILE for the unsigned order"
    );
    let git = gix::discover(path)?;
    let origin = git
        .config_snapshot()
        .string("remote.origin.url")
        .and_then(|url| github_name(&String::from_utf8_lossy(&url)));
    let repo =
        arg(args, "--github-repo", origin.as_deref().unwrap_or_default()).to_ascii_lowercase();
    let valid = |word: &str| {
        !word.is_empty()
            && !matches!(word, "." | "..")
            && word
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    let (owner, name) = repo
        .split_once('/')
        .context("recall needs --github-repo owner/name")?;
    ensure!(
        valid(owner) && valid(name),
        "invalid GitHub repository {repo:?}"
    );
    ensure!(
        !apply || origin.as_deref() == Some(&repo),
        "recall --apply requires the clone's GitHub origin to match {repo}"
    );
    let head = git.head_name()?;
    let checkout = head
        .as_ref()
        .and_then(|name| std::str::from_utf8(name.as_bstr()).ok());
    let default_wip = format!("wip/{owner}");
    let wip_branch = arg(
        args,
        "--wip-branch",
        checkout
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .filter(|b| b.starts_with("wip/"))
            .unwrap_or(&default_wip),
    );
    let cake_owner = wip_branch
        .strip_prefix("wip/")
        .filter(|b| valid(b))
        .context("--wip-branch needs wip/<owner>")?;
    let author = arg(args, "--author", cake_owner).to_ascii_lowercase();
    ensure!(
        valid(author.strip_suffix("[bot]").unwrap_or(&author)),
        "invalid GitHub author {author:?}"
    );
    let github = arg(args, "--github", "");
    let socket = || {
        cake_gh::hub::default_socket(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
    };
    let github = if github.is_empty() {
        format!(
            "unix:{}",
            socket()
                .context("cake hub socket path is unavailable")?
                .display()
        )
    } else {
        ensure!(
            github.starts_with("unix:") || github.starts_with("http://"),
            "recall needs a cake hub socket or loopback URL"
        );
        github
    };
    let pulls = open_pulls(
        &cake_gh::client::Client::ambient(&github),
        &repo,
        &author,
        now,
    )?;
    let mut slices = Vec::new();
    let mut ice = None;
    if pulls.iter().any(|pr| {
        pr.head.branch != wip_branch
            || pr
                .head
                .repo
                .as_ref()
                .is_none_or(|h| !h.full_name.eq_ignore_ascii_case(&repo))
    }) {
        let wip = tree::rev(
            path,
            &arg(args, "--wip", &format!("refs/heads/{wip_branch}")),
        )?;
        let plan = arg(args, "--plan", "");
        let (text, cut) = if plan.is_empty() {
            let (text, intents, _) =
                crate::derived_plan(path, &arg(args, "--base", "main"), &wip, Some(&repo))?;
            ensure!(
                !intents.slices.is_empty(),
                "no current slices could be derived; give the current plan with --plan"
            );
            let cut = Cut::parse(&text)?;
            (text, cut)
        } else {
            let text = crate::read_plan(&plan)?;
            // Legacy plans can carry PR presentation fields. Recall uses the cut and branch mapping.
            let cut = Cut::parse(&text)?;
            (text, cut)
        };
        if let Some(plan_repo) = &cut.meta.repo {
            ensure!(
                plan_repo.eq_ignore_ascii_case(&repo),
                "the plan belongs to {plan_repo}, not {repo}"
            );
        }
        let base = arg(args, "--base", cut.meta.base.as_deref().unwrap_or("main"));
        let lock_file = arg(args, "--lock", "");
        let on_disk_path = if lock_file.is_empty() {
            let beside = if plan.is_empty() {
                path.join("cake.lock")
            } else {
                Path::new(&plan).with_file_name("cake.lock")
            };
            beside.try_exists()?.then_some(beside)
        } else {
            Some(PathBuf::from(lock_file))
        };
        let on_disk = on_disk_path
            .map(|p| -> Result<_> {
                lock::Lock::parse(&std::fs::read_to_string(&p)?)
                    .with_context(|| format!("reading {}", p.display()))
            })
            .transpose()?;
        let locked_wip = on_disk
            .as_ref()
            .and_then(|lock| lock::iced_below(path, &cut, lock, &wip));
        let slice_wip = locked_wip.as_deref().unwrap_or(&wip);
        let iced = lock::ice(path, &base, slice_wip, &text, &cut)
            .map_err(|errors| anyhow::anyhow!(errors.join("\n")))?;
        if let Some(on_disk) = on_disk {
            let stale = lock::stale(&on_disk, &iced);
            ensure!(stale.is_empty(), "stale cake.lock: {}", stale.join(", "));
        }
        slices = cake_core::bake::bake(
            path,
            &base,
            slice_wip,
            &cut,
            &iced,
            |id| cake_gh::head_of(&cut, id),
            None,
            None,
        )?;
        ice = Some(iced);
    }
    let rows = report(&repo, &wip_branch, &slices, &pulls)?;
    let mut order_file = None;
    if apply
        && let Some(iced) = &ice
        && write_order(Path::new(&out), &repo, &author, iced, &rows, now)?
    {
        order_file = Some(out);
    }
    if as_json {
        cake_core::redacted_println!(
            "{}",
            json!({"repo": repo, "author": author, "prs": rows, "order_file": order_file})
        );
    } else {
        if rows.is_empty() {
            cake_core::redacted_println!("{repo}: no open PRs by {author}");
        }
        for row in &rows {
            let status = match row.status {
                Status::BackedSlice => "backed (slice)",
                Status::BackedWip => "backed (wip)",
                Status::Stale => "stale (slice branch but head differs from the served slice)",
                Status::Unbacked => "unbacked",
            };
            cake_core::redacted_println!(
                "{repo}#{} {} {} {status}",
                row.number, row.branch, row.head_sha
            );
        }
        if let Some(file) = order_file {
            cake_core::redacted_println!("Unsigned recall order written to {file}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_pins_only_the_authors_stale_and_unbacked_open_prs() -> Result<()> {
        let text = "[[slice]]\nid = 'one'\nhead = 'quality/one'\n[[slice]]\nid = 'two'\nhead = 'quality/two'\n[fridge]\ntake = []\n";
        let cut = Cut::load(text)?;
        let head = |i| format!("{i:040x}");
        let slices: Vec<_> = cut
            .slices
            .iter()
            .enumerate()
            .map(|(i, s)| Baked {
                slice: s.id.clone(),
                branch: cake_gh::head_of(&cut, &s.id),
                commit: head(i + 1),
                parent: head(7),
                tree: head(i + 10),
                was: None,
                dropped: vec![],
            })
            .collect();
        let iced = lock::Lock {
            plan_sha256: sha256(text),
            base: head(7),
            wip: head(8),
            final_tree: head(11),
            steps: slices
                .iter()
                .map(|slice| lock::Step {
                    owner: slice.slice.clone(),
                    tree: slice.tree.clone(),
                    baked: None,
                })
                .collect(),
            selectors: vec![],
        };
        let pull = |number, author, repo, branch, sha| {
            json!({
                "number": number, "user": {"login": author}, "head": {"ref": branch, "sha": head(sha), "repo": {"full_name": repo}}
            })
        };
        let repo = "owner/cake";
        let pulls = author_pulls(
            vec![
                pull(1, "Alice", repo, "quality/one", 1),
                pull(2, "Alice", repo, "quality/two", 3),
                pull(3, "Alice", repo, "some-work", 4),
                pull(4, "Bob", repo, "someone-elses-work", 5),
                pull(5, "Alice", repo, "wip/alice", 6),
                pull(6, "Alice", "fork/cake", "quality/one", 1),
            ],
            "alice",
        )?;
        let rows = report(repo, "wip/alice", &slices, &pulls)?;
        assert!(rows.iter().map(|r| (r.number, r.status)).eq([
            (1, Status::BackedSlice),
            (2, Status::Stale),
            (3, Status::Unbacked),
            (5, Status::BackedWip),
            (6, Status::Unbacked),
        ]));
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("order.json");
        assert!(!write_order(&file, repo, "alice", &iced, &rows[..1], 1)?);
        assert!(!file.exists());
        assert!(write_order(&file, repo, "alice", &iced, &rows, 1)?);
        let written = std::fs::read_to_string(&file)?;
        let snap: Value = serde_json::from_str(&written)?;
        let intent = &snap["intent"];
        let hash = sha256(&serde_json::to_string(intent)?);
        assert_eq!(
            snap["order"],
            format!("cake recall owner/cake wip {} plan {hash}", head(8))
        );
        assert_eq!(intent["author"], "alice");
        assert_eq!(
            intent["close"],
            json!([
                {"number": 2, "branch": "quality/two", "head_sha": head(3), "comment": "Replaced by cake slice two."},
                {"number": 3, "branch": "some-work", "head_sha": head(4), "comment": "not backed by a cake slice"},
                {"number": 6, "branch": "quality/one", "head_sha": head(1), "comment": "not backed by a cake slice"},
            ])
        );
        assert!(write_order(&file, repo, "alice", &iced, &rows, 2).is_err());
        assert_eq!(std::fs::read_to_string(&file)?, written);
        Ok(())
    }
}
