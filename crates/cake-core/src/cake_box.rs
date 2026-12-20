//! The cake-box destination, transport plans and fixed check recipes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};

use crate::{check, tree, trunk};

const BOX: &str = "work-goal1-claxbot-pay";
/// The Planar pool whose members (named `<POOL>-xxxx`) are the only other boxes `--box` may name.
/// Its one declaration in the mesh is the planar/ module of bdelanghe/infra; this name must match it.
const POOL: &str = "seats";
/// Planar names a member `<pool>-` plus four lowercase letters or digits; the length keeps the
/// pool's golden box (`seats-golden`) and anything else under the prefix out of the set.
const MEMBER_SUFFIX_LEN: usize = 4;
const ROUTE: &str = "planar-jump";
const ABSORB_REF: &str = "refs/heads/absorb-wip";

#[derive(Clone, Copy)]
enum Recipe {
    ClaxCheck,
    HomeChecks,
}

impl Recipe {
    fn name(self) -> &'static str {
        match self {
            Self::ClaxCheck => "clax-check",
            Self::HomeChecks => "home-checks",
        }
    }

    fn parse(args: &[&str]) -> Result<(Self, Option<String>)> {
        match args {
            ["clax-check"] => Ok((Self::ClaxCheck, None)),
            ["home-checks", sha] => {
                ensure!(
                    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                    "home-checks requires a full 40-digit Git SHA"
                );
                Ok((Self::HomeChecks, Some(sha.to_string())))
            }
            _ => bail!("expected clax-check or home-checks <sha>"),
        }
    }

    fn bare(self) -> &'static str {
        match self {
            Self::ClaxCheck => "/home/bobby/clax.git",
            Self::HomeChecks => "/home/bobby/home.git",
        }
    }
}

// Mirrors env.ONLY in home's .github/workflows-nix/eval.nix, PR Linux step.
const HOME_ONLY: &str = "selftest-entity-catalogue-scan repo-identity-current home-packages-evaluate";

const WORKER: &str = "__box-worker";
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

pub const USAGE: &str = "cake box [--box <box>] push [--repo clax|home] <ref> --lease <sha> [--apply]\n  cake box [--box <box>] run <name> [--apply] -- clax-check\n  cake box [--box <box>] run <name> [--apply] -- home-checks <sha>\n  cake box [--box <box>] status <name> [--apply]\n  <box>: work-goal1-claxbot-pay (the default) or a member of pool seats (seats-xxxx)";

#[derive(Debug)]
pub struct Plan {
    argv: Vec<String>,
    apply: bool,
}

impl Plan {
    fn new<const N: usize>(argv: [String; N], apply: bool) -> Self {
        Self {
            argv: argv.into(),
            apply,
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

/// The cake-box itself or one member of pool [`POOL`]: a closed set, so `--box` reaches no other box.
fn checked_box(name: &str) -> Result<&str> {
    let name = checked_name(name)?;
    ensure!(
        name == BOX
            || name
                .strip_prefix(POOL)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|member| {
                    member.len() == MEMBER_SUFFIX_LEN
                        && member
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                }),
        "--box {name:?} is neither {BOX} nor a member of pool {POOL} ({POOL}-xxxx)"
    );
    Ok(name)
}

fn target(dest: &str) -> String {
    format!("{dest}@{ROUTE}")
}

fn push_plan(dest: &str, recipe: Recipe, reference: &str, lease: &str, apply: bool) -> Result<Plan> {
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    if branch != "absorb-wip" || matches!(recipe, Recipe::HomeChecks) {
        let expected = match recipe {
            Recipe::ClaxCheck => "expected absorb-wip or scratch/<name>",
            Recipe::HomeChecks => "expected scratch/<name>",
        };
        checked_name(branch.strip_prefix("scratch/").context(expected)?)?;
    }
    ensure!(
        lease.len() == 40 && lease.bytes().all(|b| b.is_ascii_hexdigit()),
        "--lease requires a full 40-digit Git SHA"
    );
    let remote = format!("ssh://{}{}", target(dest), recipe.bare());
    let push = trunk::Push {
        remote: &remote,
        branch,
        lease,
        source: "HEAD",
    };
    let mut argv = vec!["git".into(), "-c".into(), "push.gpgSign=false".into()];
    argv.extend(trunk::named_push_args("cake box push", &push, trunk::ALWAYS)?);
    Ok(Plan { argv, apply })
}

fn run_plan(dest: &str, name: &str, args: &[&str], apply: bool) -> Result<Plan> {
    let name = checked_name(name)?;
    let (recipe, sha) = Recipe::parse(args)?;
    let mut argv = vec![
        "ssh".into(),
        "-T".into(),
        target(dest),
        "session".into(),
        "start".into(),
        format!("cake-box-{name}"),
        "--".into(),
        "cake".into(),
        WORKER.into(),
        "run".into(),
        name.into(),
        recipe.name().into(),
    ];
    argv.extend(sha);
    Ok(Plan { argv, apply })
}

fn status_plan(dest: &str, name: &str, apply: bool) -> Result<Plan> {
    Ok(Plan::new(
        [
            "ssh",
            "-T",
            &target(dest),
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
        ["--box", dest, rest @ ..] => plan_for(checked_box(dest)?, rest),
        _ => plan_for(BOX, args),
    }
}

fn plan_for(dest: &str, args: &[&str]) -> Result<Plan> {
    match args {
        [trunk::PUSH_VERB, "--repo", repo, rest @ ..] => {
            let recipe = match *repo {
                "clax" => Recipe::ClaxCheck,
                "home" => Recipe::HomeChecks,
                _ => bail!("expected --repo clax or home"),
            };
            plan_push(dest, recipe, rest)
        }
        [trunk::PUSH_VERB, rest @ ..] => plan_push(dest, Recipe::ClaxCheck, rest),
        ["run", name, "--", "clax-check", "--apply"] => run_plan(dest, name, &["clax-check"], true),
        ["run", name, "--", recipe @ ..] => run_plan(dest, name, recipe, false),
        ["run", name, "--apply", "--", recipe @ ..] => run_plan(dest, name, recipe, true),
        ["status", name] => status_plan(dest, name, false),
        ["status", name, "--apply"] => status_plan(dest, name, true),
        _ => bail!("usage: {USAGE}"),
    }
}

fn plan_push(dest: &str, recipe: Recipe, args: &[&str]) -> Result<Plan> {
    match args {
        [reference, "--lease", lease] => push_plan(dest, recipe, reference, lease, false),
        [reference, "--lease", lease, "--apply"] => push_plan(dest, recipe, reference, lease, true),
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
    let repo = Path::new(Recipe::ClaxCheck.bare());
    let commit = tree::rev(repo, ABSORB_REF)?;
    writeln!(log, "{} on {ABSORB_REF} at {commit}", Recipe::ClaxCheck.name())?;
    let work = tempfile::tempdir()?;
    check::extract(repo, &commit, work.path())?;
    for (program, args) in CHECKS {
        writeln!(log, "$ {program} {}", args.join(" "))?;
        // Caller-named by design: `node` and `cargo` are the box's own toolchain, found once on
        // the box's PATH and run by absolute path. Passed back in: PATH, HOME, TMPDIR, LANG,
        // LC_ALL, CARGO_HOME, RUSTUP_HOME, RUSTUP_TOOLCHAIN, CARGO_TARGET_DIR, NODE_PATH.
        let status = crate::pinned_tools::caller_named(
            &crate::pinned_tools::caller_named_on_path(program)?,
            &[
                "PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "CARGO_HOME", "RUSTUP_HOME",
                "RUSTUP_TOOLCHAIN", "CARGO_TARGET_DIR", "NODE_PATH",
            ],
        )?
            .args(*args)
            .current_dir(work.path())
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .status()
            .with_context(|| format!("run {program}"))?;
        if !status.success() {
            return Ok(exit_code(status));
        }
    }
    Ok(0)
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(1)
    }
}

fn home_checks(log: &mut File, sha: &str, repo: &Path, out: &Path) -> Result<i32> {
    writeln!(log, "{} at {sha}", Recipe::HomeChecks.name())?;
    let commit = tree::rev(repo, sha)
        .with_context(|| format!("commit {sha} is absent from {}", repo.display()))?;
    ensure!(commit.eq_ignore_ascii_case(sha), "{sha} is not a commit SHA");
    let first_parent = tree::rev(repo, &format!("{commit}^1"))?;
    writeln!(log, "first parent: {first_parent}")?;

    let work = tempfile::tempdir()?;
    let checkout = work.path().join("checkout");
    let runner_temp = tempfile::tempdir()?;
    // a fresh repository that fetches the one commit through git_guard's one fetch wrapper (no
    // submodule recursion), by the pinned git, rather than a clone
    std::fs::create_dir(&checkout).context("make the checkout directory")?;
    tree::git(&checkout, &["init", "--quiet"], &[], None).context("init the checkout")?;
    let source = repo.to_str().context("home.git's path is not UTF-8")?;
    tree::git(&checkout, &crate::git_guard::fetch(&["--quiet", "--no-tags", source, &commit]), &[], None)
        .context("fetch the commit from home.git")?;
    writeln!(log, "fetched {commit}")?;
    tree::git(
        &checkout,
        &["checkout", "--quiet", "--detach", &commit],
        &[],
        None,
    )?;

    // Caller-named by design: home's check script runs under the box's own bash and nix, found
    // once on the box's PATH and run by absolute path. Passed back in: PATH, HOME, USER, TMPDIR,
    // LANG, LC_ALL, XDG_CACHE_HOME, XDG_CONFIG_HOME, NIX_PATH, NIX_REMOTE, NIX_CONFIG,
    // NIX_SSL_CERT_FILE, SSL_CERT_FILE.
    let status = crate::pinned_tools::caller_named(
        &crate::pinned_tools::caller_named_on_path("bash")?,
        &[
            "PATH", "HOME", "USER", "TMPDIR", "LANG", "LC_ALL", "XDG_CACHE_HOME", "XDG_CONFIG_HOME",
            "NIX_PATH", "NIX_REMOTE", "NIX_CONFIG", "NIX_SSL_CERT_FILE", "SSL_CERT_FILE",
        ],
    )?
        .arg(".github/workflows-nix/run/prove-checks.sh")
        .current_dir(&checkout)
        .env("CHECKS_SYSTEM", "x86_64-linux")
        .env("ONLY", HOME_ONLY)
        .env("ONLY_TOUCHED", "HEAD^1")
        .env("RUNNER_TEMP", runner_temp.path())
        .env("CHECK_ROOTS", out.canonicalize()?.join("check-roots"))
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .status()
        .context("run home prove-checks.sh")?;
    Ok(exit_code(status))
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
        ["run", name, args @ ..] => {
            let (recipe, sha) = Recipe::parse(args)?;
            let name = checked_name(name)?;
            match (recipe, sha) {
                (Recipe::ClaxCheck, None) => run_job(out, name, clax_check)?,
                (Recipe::HomeChecks, Some(sha)) => run_job(out, name, |log| {
                    home_checks(log, &sha, Path::new(recipe.bare()), out)
                })?,
                _ => bail!("invalid recipe arguments"),
            }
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
    fn home_checks_dry_and_apply_plan_the_same_sha() -> Result<()> {
        let dry = plan(&["run", "home-1", "--", "home-checks", LEASE])?;
        assert!(dry.is_dry_run());
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        let apply = plan(&["run", "home-1", "--apply", "--", "home-checks", LEASE])?;
        assert!(!apply.is_dry_run());
        apply.execute(|argv| {
            assert_eq!(argv, dry.argv());
            assert_eq!(argv, [
                "ssh", "-T", "work-goal1-claxbot-pay@planar-jump",
                "session", "start", "cake-box-home-1", "--", "cake",
                "__box-worker", "run", "home-1", "home-checks", LEASE,
            ]);
            Ok(())
        })
    }

    #[test]
    fn home_push_targets_home_bare_repo() -> Result<()> {
        let push = plan(&[trunk::PUSH_VERB, "--repo", "home", "scratch/home-1", "--lease", LEASE])?;
        assert_eq!(
            push.argv().iter().rev().nth(1).map(String::as_str),
            Some("ssh://work-goal1-claxbot-pay@planar-jump/home/bobby/home.git")
        );
        assert_eq!(
            push.argv().last().map(String::as_str),
            Some("HEAD:refs/heads/scratch/home-1")
        );
        assert!(plan(&[trunk::PUSH_VERB, "--repo", "home", "absorb-wip", "--lease", LEASE]).is_err());
        assert!(plan(&[trunk::PUSH_VERB, "--repo", "other", "scratch/home-1", "--lease", LEASE]).is_err());
        assert_eq!(
            plan(&[trunk::PUSH_VERB, "--repo", "clax", "absorb-wip", "--lease", LEASE])?.argv(),
            plan(&[trunk::PUSH_VERB, "absorb-wip", "--lease", LEASE])?.argv(),
        );
        Ok(())
    }

    #[test]
    fn recipe_arguments_are_closed_on_client_and_worker() {
        let out = tempfile::tempdir().unwrap();
        for args in [
            vec!["other"],
            vec!["home-checks"],
            vec!["home-checks", "abcd"],
            vec!["home-checks", "z284969b013f7ddc5d742613bcc0afa515112f49"],
            vec!["clax-check", LEASE],
        ] {
            let mut client = vec!["run", "job", "--"];
            client.extend_from_slice(&args);
            assert!(plan(&client).is_err());
            let mut worker_args = vec!["run", "job"];
            worker_args.extend_from_slice(&args);
            assert!(worker(out.path(), &worker_args).is_err());
        }
        assert!(!out.path().join("job.log").exists());
    }

    #[test]
    fn home_checks_fetch_the_commit_and_run_its_check_script() -> Result<()> {
        let src = tempfile::tempdir()?;
        let ids: &[(&str, &str)] = &[
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@t"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@t"),
        ];
        tree::git(src.path(), &["init", "--quiet", "--bare"], &[], None)?;
        let work = tempfile::tempdir()?;
        tree::git(work.path(), &["init", "--quiet"], &[], None)?;
        tree::git(work.path(), &["commit", "--quiet", "--allow-empty", "-m", "base"], ids, None)?;
        let script = work.path().join(".github/workflows-nix/run");
        std::fs::create_dir_all(&script)?;
        std::fs::write(script.join("prove-checks.sh"), "echo checked \"$ONLY_TOUCHED\"\nexit 0\n")?;
        tree::git(work.path(), &["add", "."], &[], None)?;
        tree::git(work.path(), &["commit", "--quiet", "-m", "checks"], ids, None)?;
        let sha = tree::rev(work.path(), "HEAD")?;
        let dest = format!("{sha}:refs/heads/scratch/t");
        tree::git(work.path(), &[trunk::PUSH_VERB, "--quiet", src.path().to_str().unwrap(), &dest], &[], None)?;
        let out = tempfile::tempdir()?;
        run_job(out.path(), "fetched", |log| home_checks(log, &sha, src.path(), out.path()))?;
        let status = job_status(out.path(), "fetched")?;
        assert!(status.starts_with("fetched: exit 0\n"), "{status}");
        assert!(status.contains("checked HEAD^1"), "{status}");
        Ok(())
    }

    #[test]
    fn home_checks_missing_commit_records_failure() -> Result<()> {
        let repo = tempfile::tempdir()?;
        tree::git(repo.path(), &["init", "--bare", "--quiet"], &[], None)?;
        let out = tempfile::tempdir()?;
        run_job(out.path(), "missing", |log| {
            home_checks(log, LEASE, repo.path(), out.path())
        })?;
        let status = job_status(out.path(), "missing")?;
        assert!(status.starts_with("missing: exit 1\n"));
        assert!(status.contains(&format!("commit {LEASE} is absent")));
        Ok(())
    }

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

    #[test]
    fn box_names_a_pool_member_or_the_cake_box_and_nothing_else() -> Result<()> {
        let push = plan(&[
            "--box",
            "seats-vqw7",
            trunk::PUSH_VERB,
            "scratch/run-1",
            "--lease",
            LEASE,
        ])?;
        assert_eq!(
            push.argv().iter().rev().nth(1).map(String::as_str),
            Some("ssh://seats-vqw7@planar-jump/home/bobby/clax.git")
        );
        let run = plan(&["--box", "seats-vqw7", "run", "c-1", "--", "clax-check"])?;
        assert_eq!(run.argv()[2], "seats-vqw7@planar-jump");
        let status = plan(&["--box", "seats-vqw7", "status", "c-1", "--apply"])?;
        assert!(!status.is_dry_run());
        assert_eq!(status.argv()[2], "seats-vqw7@planar-jump");
        let default = plan(&["--box", BOX, "status", "c-1"])?;
        assert_eq!(default.argv(), plan(&["status", "c-1"])?.argv());
        for dest in [
            "seats-",
            "seats",
            "seats-ABC",
            "seats-a_b",
            "seats-small-a1b2",
            "seatsa1b2",
            "seats-golden",
            "seats-abc",
            "seats-abcde",
            "clax-golden-small",
            "work-goal1-claxbot-pay2",
            "seats-a;id",
            "seats-../x",
            "-oProxyCommand=id",
            "planar-jump",
        ] {
            assert!(plan(&["--box", dest, "status", "c-1"]).is_err(), "{dest}");
        }
        assert!(plan(&["--box", "seats-vqw7", "--box", BOX, "status", "c-1"]).is_err());
        assert!(plan(&["status", "c-1", "--box", "seats-vqw7"]).is_err());
        Ok(())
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
