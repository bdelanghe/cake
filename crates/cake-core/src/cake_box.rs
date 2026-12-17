//! The Clax cake-box destination, transport plans and fixed check recipe.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};

use crate::{check, mirror, tree, trunk};

const BOX: &str = "work-goal1-claxbot-pay";
const ROUTE: &str = "planar-jump";
const BARE: &str = "/home/bobby/clax.git";
const ABSORB_REF: &str = "refs/heads/absorb-wip";
const RECIPE: &str = "clax-check";
const WORKER: &str = "__box-worker";
/// The repositories the box has a bare repository for, and where: `cake box fetch` reads nothing else.
const FETCHABLE: &[(&str, &str)] = &[("empathic/clax", BARE)];
/// Where a fetched branch lands in the box's bare repository: never `refs/heads/`, so `absorb-wip`
/// and `scratch/*`, the box's own branches, are never moved by a fetch. The namespace is cake's: the
/// box talks to GitHub only through cake, as a proxy, never directly (Bobby 2026-12-17), so it has
/// no github remote, not even in a ref name.
const FETCHED: &str = "refs/remotes/cake/";
const CHECKS: &[(&str, &[&str])] = &[
    (
        "node",
        &[
            "--test",
            "crates/clax-worker/deploy-lib.test.mjs",
            "crates/clax-worker/test-deploy-config.mjs",
        ],
    ),
    ("cargo", &["check", "--locked"]),
    (
        "cargo",
        &[
            "test",
            "--locked",
            "-p",
            "clax-server",
            "--test",
            "api_clax_admin_payments",
        ],
    ),
];

pub const USAGE: &str = "cake box push <ref> --lease <sha> [--apply]\n  cake box fetch <owner/repo> <branch> [--apply]\n  cake box run <name> [--apply] -- clax-check\n  cake box status <name> [--apply]";

#[derive(Debug)]
pub struct Plan {
    argv: Vec<String>,
    apply: bool,
    /// `cake box fetch`: the mirror to update (path, origin URL) before `argv` pushes from it
    fetch: Option<(PathBuf, String)>,
}

impl Plan {
    fn new<const N: usize>(argv: [String; N], apply: bool) -> Self {
        Self {
            argv: argv.into(),
            apply,
            fetch: None,
        }
    }

    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    pub fn is_dry_run(&self) -> bool {
        !self.apply
    }

    pub fn execute(&self, transport: impl FnOnce(&[String]) -> Result<()>) -> Result<()> {
        if self.apply {
            if let Some((path, url)) = &self.fetch {
                mirror::fetch_into(path, url)?;
            }
            transport(self.argv())?;
        }
        Ok(())
    }
}

fn checked_name(name: &str) -> Result<&str> {
    ensure!(
        name.len() <= 64
            && name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "invalid cake-box name {name:?}: use 1–64 letters, digits, hyphens or underscores, starting with a letter or digit"
    );
    Ok(name)
}

fn target() -> String {
    format!("{BOX}@{ROUTE}")
}

fn push_plan(reference: &str, lease: &str, apply: bool) -> Result<Plan> {
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    if branch != "absorb-wip" {
        checked_name(
            branch
                .strip_prefix("scratch/")
                .context("expected absorb-wip or scratch/<name>")?,
        )?;
    }
    ensure!(
        lease.len() == 40 && lease.bytes().all(|b| b.is_ascii_hexdigit()),
        "--lease requires a full 40-digit Git SHA"
    );
    let remote = format!("ssh://{}{BARE}", target());
    let push = trunk::Push {
        remote: &remote,
        branch,
        lease,
        source: "HEAD",
    };
    let mut argv = vec!["git".into(), "-c".into(), "push.gpgSign=false".into()];
    argv.extend(trunk::push_args("cake box push", &push, trunk::ALWAYS)?);
    Ok(Plan {
        argv,
        apply,
        fetch: None,
    })
}

/// A branch name `cake box fetch` passes to Git as part of a refspec: no option, no range, no
/// glob, no ref-name trick (`git check-ref-format`'s rules, the ones a branch can break here).
fn checked_branch(branch: &str) -> Result<&str> {
    ensure!(
        !branch.is_empty()
            && branch.len() <= 200
            && branch.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'/'))
            && !branch.starts_with(['-', '/', '.'])
            && !branch.ends_with(['/', '.'])
            && !branch.ends_with(".lock")
            && !branch.contains("..")
            && !branch.contains("//")
            && !branch.contains("/.")
            && !branch.starts_with("refs/"),
        "invalid branch {branch:?}: a branch name such as wip/bdelanghe (letters, digits, - _ . /)"
    );
    Ok(branch)
}

/// `cake box fetch <owner/repo> <branch>`: the box reads a GitHub branch with no credential of its
/// own. cake updates its mirror of the repository from `origin` (on this side), then pushes the
/// branch from the mirror to `refs/remotes/cake/<branch>` in the box's bare repository, over the
/// same route `cake box push` uses. Forced, as `git fetch` updates a remote-tracking ref; never a
/// branch of the box's own.
fn fetch_plan_at(repo: &str, branch: &str, apply: bool, origin: String, mirror: PathBuf) -> Result<Plan> {
    let branch = checked_branch(branch)?;
    let (_, bare) = FETCHABLE
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(repo))
        .with_context(|| format!("the cake-box has no bare repository for {repo:?}; it fetches only {}", FETCHABLE.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")))?;
    let argv = [
        "git".to_string(),
        "-C".into(),
        mirror.display().to_string(),
        "-c".into(),
        "push.gpgSign=false".into(),
        "-c".into(),
        "core.fsmonitor=false".into(),
        trunk::PUSH_VERB.into(),
        "-q".into(),
        "--no-recurse-submodules".into(),
        "--no-follow-tags".into(),
        "--".into(),
        format!("ssh://{}{bare}", target()),
        format!("+refs/heads/{branch}:{FETCHED}{branch}"),
    ];
    Ok(Plan {
        argv: argv.into(),
        apply,
        fetch: Some((mirror, origin)),
    })
}

/// The origin of cake's mirror of `repo`: this side's bare mirror (home's git-mirror keeps it, with
/// this side's credential), so cake holds no token for a fetch either.
fn fetch_plan(repo: &str, branch: &str, apply: bool) -> Result<Plan> {
    let (owner, name) = repo
        .split_once('/')
        .context("expected owner/repo, e.g. empathic/clax")?;
    let root = match std::env::var_os("BARE_MIRROR_ROOT").filter(|r| !r.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => PathBuf::from(std::env::var_os("HOME").context("cake box fetch needs HOME or BARE_MIRROR_ROOT")?)
            .join(".local/share/bare-mirror"),
    };
    ensure!(root.is_absolute(), "BARE_MIRROR_ROOT must be an absolute path");
    let origin = format!("file://{}", root.join(owner).join(format!("{name}.git")).display());
    fetch_plan_at(repo, branch, apply, origin, mirror::path(owner, name))
}

fn run_plan(name: &str, apply: bool) -> Result<Plan> {
    let name = checked_name(name)?;
    Ok(Plan::new(
        [
            "ssh".into(),
            "-T".into(),
            target(),
            "session".into(),
            "start".into(),
            format!("cake-box-{name}"),
            "--".into(),
            "cake".into(),
            WORKER.into(),
            "run".into(),
            name.into(),
            RECIPE.into(),
        ],
        apply,
    ))
}

fn status_plan(name: &str, apply: bool) -> Result<Plan> {
    Ok(Plan::new(
        [
            "ssh",
            "-T",
            &target(),
            "cake",
            WORKER,
            "status",
            checked_name(name)?,
        ]
        .map(str::to_owned),
        apply,
    ))
}

pub fn plan(args: &[&str]) -> Result<Plan> {
    match args {
        [trunk::PUSH_VERB, reference, "--lease", lease] => push_plan(reference, lease, false),
        [trunk::PUSH_VERB, reference, "--lease", lease, "--apply"] => {
            push_plan(reference, lease, true)
        }
        ["fetch", repo, branch] => fetch_plan(repo, branch, false),
        ["fetch", repo, branch, "--apply"] => fetch_plan(repo, branch, true),
        ["run", name, "--", RECIPE] => run_plan(name, false),
        ["run", name, "--apply", "--", RECIPE] | ["run", name, "--", RECIPE, "--apply"] => {
            run_plan(name, true)
        }
        ["status", name] => status_plan(name, false),
        ["status", name, "--apply"] => status_plan(name, true),
        _ => bail!("usage: {USAGE}"),
    }
}

fn run_job(out: &Path, name: &str, recipe: impl FnOnce(&mut File) -> Result<i32>) -> Result<()> {
    fs::create_dir_all(out)?;
    let rc = out.join(format!("{name}.rc"));
    ensure!(
        !rc.try_exists()?,
        "cake-box job {name} already has a result"
    );
    let mut result = tempfile::NamedTempFile::new_in(out)?;
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out.join(format!("{name}.log")))
        .with_context(|| format!("claim log for cake-box job {name}; use a fresh job name"))?;

    let code = match recipe(&mut log) {
        Ok(code) => code,
        Err(err) => {
            // Publish the failure even if the filesystem cannot append the diagnostic.
            let _ = writeln!(log, "{err:#}");
            1
        }
    };
    writeln!(result, "{code}")?;
    result.persist_noclobber(rc)?;
    Ok(())
}

fn clax_check(log: &mut File) -> Result<i32> {
    let repo = Path::new(BARE);
    let commit = tree::rev(repo, ABSORB_REF)?;
    writeln!(log, "{RECIPE} on {ABSORB_REF} at {commit}")?;
    let work = tempfile::tempdir()?;
    check::extract(repo, &commit, work.path())?;
    for (program, args) in CHECKS {
        writeln!(log, "$ {program} {}", args.join(" "))?;
        let status = Command::new(program)
            .args(*args)
            .current_dir(work.path())
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .status()
            .with_context(|| format!("run {program}"))?;
        if !status.success() {
            #[cfg(unix)]
            use std::os::unix::process::ExitStatusExt;
            #[cfg(unix)]
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
            #[cfg(not(unix))]
            let code = status.code().unwrap_or(1);
            return Ok(code);
        }
    }
    Ok(0)
}

fn job_status(out: &Path, name: &str) -> Result<String> {
    let status = match fs::read_to_string(out.join(format!("{name}.rc"))) {
        Ok(rc) => format!(
            "{name}: exit {}",
            rc.trim()
                .parse::<i32>()
                .context("invalid cake-box exit code")?
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            format!("{name}: no exit code recorded")
        }
        Err(err) => return Err(err).context("read cake-box exit code"),
    };
    let mut log = File::open(out.join(format!("{name}.log")))
        .with_context(|| format!("read log for cake-box job {name}"))?;
    const TAIL_BYTES: u64 = 16 * 1024;
    let start = log.metadata()?.len().saturating_sub(TAIL_BYTES);
    log.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    log.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let tail: Vec<_> = text.lines().rev().take(40).collect();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    Ok(format!("{status}\n{tail}"))
}

pub fn worker(out: &Path, args: &[&str]) -> Result<Option<String>> {
    match args {
        ["run", name, RECIPE] => {
            run_job(out, checked_name(name)?, clax_check)?;
            Ok(None)
        }
        ["status", name] => job_status(out, checked_name(name)?).map(Some),
        _ => bail!("unknown cake-box worker operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEASE: &str = "f284969b013f7ddc5d742613bcc0afa515112f49";

    #[test]
    fn dry_and_apply_use_the_same_leased_jumphost_argv() -> Result<()> {
        let dry = plan(&[trunk::PUSH_VERB, "absorb-wip", "--lease", LEASE])?;
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        assert!(dry.is_dry_run());
        let apply = plan(&[
            trunk::PUSH_VERB,
            "refs/heads/absorb-wip",
            "--lease",
            LEASE,
            "--apply",
        ])?;
        assert!(!apply.is_dry_run());
        apply.execute(|argv| {
            assert_eq!(argv, dry.argv());
            assert_eq!(
                argv,
                [
                    "git",
                    "-c",
                    "push.gpgSign=false",
                    "-c",
                    "core.fsmonitor=false",
                    trunk::PUSH_VERB,
                    "-q",
                    &format!("--force-with-lease=refs/heads/absorb-wip:{LEASE}"),
                    "--no-recurse-submodules",
                    "--no-follow-tags",
                    "--",
                    "ssh://work-goal1-claxbot-pay@planar-jump/home/bobby/clax.git",
                    "HEAD:refs/heads/absorb-wip",
                ]
            );
            Ok(())
        })
    }

    #[test]
    fn run_and_status_send_one_fixed_remote_command() -> Result<()> {
        let expected = [
            "ssh",
            "-T",
            "work-goal1-claxbot-pay@planar-jump",
            "session",
            "start",
            "cake-box-clax-check-1",
            "--",
            "cake",
            "__box-worker",
            "run",
            "clax-check-1",
            "clax-check",
        ];
        let dry = plan(&["run", "clax-check-1", "--", "clax-check"])?;
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        assert_eq!(dry.argv(), expected);
        plan(&["run", "clax-check-1", "--apply", "--", "clax-check"])?.execute(|argv| {
            assert_eq!(argv, expected);
            Ok(())
        })?;
        plan(&["status", "clax-check-1", "--apply"])?.execute(|argv| {
            assert_eq!(
                argv,
                [
                    "ssh",
                    "-T",
                    "work-goal1-claxbot-pay@planar-jump",
                    "cake",
                    "__box-worker",
                    "status",
                    "clax-check-1",
                ]
            );
            Ok(())
        })
    }

    #[test]
    fn refuses_other_destinations_commands_and_unsafe_words() {
        for branch in [
            "main",
            "34-30-114-9.sslip.io",
            "refs/tags/absorb-wip",
            "scratch/../main",
            "scratch/a:b",
        ] {
            assert!(
                plan(&[trunk::PUSH_VERB, branch, "--lease", LEASE]).is_err(),
                "{branch}"
            );
        }
        assert!(plan(&[trunk::PUSH_VERB, "absorb-wip"]).is_err());
        assert!(plan(&[trunk::PUSH_VERB, "absorb-wip", "--lease", "HEAD"]).is_err());
        assert!(plan(&[trunk::PUSH_VERB, "scratch/new-run", "--lease", LEASE]).is_ok());
        for name in ["../out", "-n", "a;id", "a|id", "a b"] {
            assert!(plan(&["run", name, "--", "clax-check"]).is_err(), "{name}");
            assert!(plan(&["status", name]).is_err(), "{name}");
        }
        assert!(plan(&["run", "job", "--", "node", "--test"]).is_err());
        assert!(worker(Path::new("."), &["run", "job", "shell"]).is_err());
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Cake test",
                "-c",
                "user.email=cake@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// The fetch argv with the box's ssh URL pointed at a local stand-in, then run.
    fn to_local_box(argv: &[String], stand_in: &Path) -> Result<()> {
        let argv: Vec<String> = argv
            .iter()
            .map(|a| {
                if a.starts_with("ssh://") {
                    stand_in.display().to_string()
                } else {
                    a.clone()
                }
            })
            .collect();
        let status = Command::new(&argv[0]).args(&argv[1..]).status()?;
        ensure!(status.success(), "{argv:?}: {status}");
        Ok(())
    }

    #[test]
    fn fetch_dry_and_apply_share_one_argv_that_writes_only_a_remote_tracking_ref() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mirror = temp.path().join("mirror.git");
        let origin = format!("file://{}", temp.path().join("origin.git").display());
        let dry = fetch_plan_at("empathic/clax", "wip/bdelanghe", false, origin.clone(), mirror.clone())?;
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        assert!(dry.is_dry_run());
        assert!(!mirror.exists(), "a dry run fetches nothing");
        let apply = fetch_plan_at("Empathic/Clax", "wip/bdelanghe", true, origin, mirror.clone())?;
        assert_eq!(apply.argv(), dry.argv());
        assert_eq!(
            dry.argv(),
            [
                "git",
                "-C",
                &mirror.display().to_string(),
                "-c",
                "push.gpgSign=false",
                "-c",
                "core.fsmonitor=false",
                trunk::PUSH_VERB,
                "-q",
                "--no-recurse-submodules",
                "--no-follow-tags",
                "--",
                "ssh://work-goal1-claxbot-pay@planar-jump/home/bobby/clax.git",
                "+refs/heads/wip/bdelanghe:refs/remotes/cake/wip/bdelanghe",
            ]
        );
        Ok(())
    }

    #[test]
    fn fetch_brings_the_branch_to_the_box_and_moves_none_of_its_own_branches() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (origin, work, stand_in) = (
            temp.path().join("origin.git"),
            temp.path().join("work"),
            temp.path().join("box.git"),
        );
        for d in [&origin, &work, &stand_in] {
            fs::create_dir(d)?;
        }
        git_in(&origin, &["init", "-q", "--bare"]);
        git_in(&stand_in, &["init", "-q", "--bare"]);
        git_in(&work, &["init", "-q", "-b", "main"]);
        fs::write(work.join("f"), "one")?;
        git_in(&work, &["add", "f"]);
        git_in(&work, &["commit", "-qm", "one"]);
        let one = git_in(&work, &["rev-parse", "HEAD"]);
        let from = work.display().to_string();
        git_in(&origin, &["fetch", "-q", &from, "main:wip/bdelanghe"]);
        // the box's own branch, which a fetch must never move
        git_in(&stand_in, &["fetch", "-q", &from, "main:absorb-wip"]);

        let mirror = temp.path().join("mirrors/empathic/clax.git");
        let url = format!("file://{}", origin.display());
        let run = || -> Result<()> {
            fetch_plan_at("empathic/clax", "wip/bdelanghe", true, url.clone(), mirror.clone())?
                .execute(|argv| to_local_box(argv, &stand_in))
        };
        run()?;
        let fetched = "refs/remotes/cake/wip/bdelanghe";
        assert_eq!(git_in(&stand_in, &["rev-parse", fetched]), one);
        assert_eq!(
            git_in(&stand_in, &["for-each-ref", "--format=%(refname)", "refs/heads/"]),
            "refs/heads/absorb-wip",
            "no branch of the box's own is created"
        );

        // the upstream branch is rewritten (not a fast-forward): the next fetch follows it, as
        // `git fetch` moves a remote-tracking ref, and the box's own branch still does not move
        git_in(&work, &["commit", "-q", "--amend", "-m", "one again"]);
        let again = git_in(&work, &["rev-parse", "HEAD"]);
        git_in(&origin, &["fetch", "-q", &from, "+main:wip/bdelanghe"]);
        run()?;
        assert_eq!(git_in(&stand_in, &["rev-parse", fetched]), again);
        assert_eq!(git_in(&stand_in, &["rev-parse", "refs/heads/absorb-wip"]), one);
        // the box is pushed to; it is given no remote, so it has nothing to reach GitHub with
        assert_eq!(git_in(&stand_in, &["remote"]), "");
        assert!(!git_in(&stand_in, &["config", "--list"]).contains("github.com"));
        Ok(())
    }

    /// "as a proxy never directly" (Bobby 2026-12-17): every Operation's argv names the box by its
    /// ssh route and cake's own ref namespace, and no GitHub URL or host, for any repo or branch.
    #[test]
    fn the_box_reaches_github_only_through_cake_never_directly() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let box_url = format!("ssh://{BOX}@{ROUTE}{BARE}");
        assert!(!box_url.to_lowercase().contains("github"), "{box_url}");
        // even when cake's own mirror is later fed over https from GitHub, that URL stays on this side
        let origin = "https://github.com/empathic/clax.git".to_string();
        let plans = [
            fetch_plan_at("empathic/clax", "wip/bdelanghe", false, origin.clone(), temp.path().join("m.git"))?,
            fetch_plan_at("empathic/clax", "main", true, origin, temp.path().join("m.git"))?,
            plan(&[trunk::PUSH_VERB, "absorb-wip", "--lease", LEASE])?,
            plan(&["run", "clax-check-1", "--", "clax-check"])?,
            plan(&["status", "clax-check-1"])?,
        ];
        for p in &plans {
            let argv = p.argv().join(" ").to_lowercase();
            assert!(!argv.contains("github.com") && !argv.contains("api.github") && !argv.contains("git@github"), "{argv}");
            assert!(!argv.contains("refs/remotes/github"), "{argv}");
        }
        let fetch = plans[0].argv();
        assert_eq!(fetch[fetch.len() - 2], box_url, "the push-down goes to the box over its ssh route");
        assert!(fetch.last().unwrap().ends_with(":refs/remotes/cake/wip/bdelanghe"));
        Ok(())
    }

    #[test]
    fn fetch_refuses_other_repositories_and_unsafe_branch_names() {
        let temp = tempfile::tempdir().unwrap();
        let at = |repo: &str, branch: &str| {
            fetch_plan_at(repo, branch, false, "file:///nowhere.git".into(), temp.path().join("m.git"))
        };
        assert!(at("empathic/clax", "wip/bdelanghe").is_ok());
        assert!(at("empathic/clax", "main").is_ok());
        for repo in ["bdelanghe/cake", "empathic/other", "empathic/clax/x", ""] {
            assert!(at(repo, "main").is_err(), "{repo}");
        }
        for branch in [
            "", "-n", "--force", "a..b", "refs/heads/main", "x.lock", "a b", "a:b", "+main", "*",
            "a//b", "/a", "a/", ".a", "a/.b", "a.", "a~1", "a^", "a@{1}", "a\\b",
        ] {
            assert!(at("empathic/clax", branch).is_err(), "{branch:?}");
        }
        assert!(plan(&["fetch", "empathic/clax"]).is_err());
        assert!(plan(&["fetch", "empathic/clax", "main", "--force"]).is_err());
        assert!(plan(&["fetch", "clax", "main"]).is_err());
    }

    #[test]
    fn job_keeps_its_log_and_exit_code_even_if_a_retry_reuses_its_name() -> Result<()> {
        let out = tempfile::tempdir()?;
        let path = out.path();
        run_job(path, "job", |log| {
            assert!(job_status(path, "job")?.contains("no exit code recorded"));
            assert!(run_job(path, "job", |_| panic!("duplicate running job")).is_err());
            for i in 0..45 {
                writeln!(log, "line {i}")?;
            }
            Ok(7)
        })?;
        assert!(run_job(path, "job", |_| panic!("duplicate completed job")).is_err());
        assert_eq!(fs::read_to_string(path.join("job.rc"))?, "7\n");
        let status = job_status(path, "job")?;
        assert_eq!(status.lines().count(), 41);
        assert!(status.starts_with("job: exit 7\nline 5\n"));
        assert!(status.ends_with("line 44"));
        run_job(path, "failed", |_| bail!("setup failed"))?;
        assert_eq!(job_status(path, "failed")?, "failed: exit 1\nsetup failed");
        Ok(())
    }
}
