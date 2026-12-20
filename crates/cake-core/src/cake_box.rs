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

// Mirrors env.ONLY in home's .github/workflows-nix/eval.nix, PR Linux step. Linux only: home-checks
// refuses elsewhere before it would be read.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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

/// Run one job: claim `<out>/<name>.log`, run the recipe, then publish `<out>/<name>.rc`.
///
/// Only this worker writes either file. A recipe that runs a program it does not trust (home-checks'
/// script) runs it in a sandbox that cannot see `out` and hands its output back through a pipe,
/// which the recipe copies into `log`. The `.rc` is written after the recipe has returned, so after
/// the sandbox and everything in it are gone: its first line is the exit code, its second the
/// record line, `record commit=<sha or -> rc=<code> log-sha256=<hex>`, the log's digest as the
/// worker finished it. The recipe names the commit it ran through `commit`.
fn run_job(
    out: &Path,
    name: &str,
    recipe: impl FnOnce(&mut File, &mut Option<String>) -> Result<i32>,
) -> Result<()> {
    fs::create_dir_all(out)?;
    let rc = out.join(format!("{name}.rc"));
    ensure!(
        !rc.try_exists()?,
        "cake-box job {name} already has a result"
    );
    let mut result = tempfile::NamedTempFile::new_in(out)?;
    let mut log = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(out.join(format!("{name}.log")))
        .with_context(|| format!("claim log for cake-box job {name}; use a fresh job name"))?;

    let mut commit = None;
    let code = match recipe(&mut log, &mut commit) {
        Ok(code) => code,
        Err(err) => {
            // Publish the failure even if the filesystem cannot append the diagnostic.
            let _ = writeln!(log, "{err:#}");
            1
        }
    };
    let digest = log_sha256(&mut log)?;
    writeln!(result, "{code}")?;
    writeln!(
        result,
        "record commit={} rc={code} log-sha256={digest}",
        commit.as_deref().unwrap_or("-")
    )?;
    result.persist_noclobber(rc)?;
    Ok(())
}

/// The sha256 of everything in `log`, read from its start through this handle.
fn log_sha256(log: &mut File) -> Result<String> {
    use sha2::{Digest, Sha256};
    log.flush()?;
    log.seek(SeekFrom::Start(0))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = log.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    log.seek(SeekFrom::End(0))?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn clax_check(log: &mut File, ran: &mut Option<String>) -> Result<i32> {
    let repo = Path::new(Recipe::ClaxCheck.bare());
    let commit = tree::rev(repo, ABSORB_REF)?;
    writeln!(log, "{} on {ABSORB_REF} at {commit}", Recipe::ClaxCheck.name())?;
    *ran = Some(commit.clone());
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

/// home-checks off Linux: refused before any git, fetch or script runs. The script runs only
/// under bwrap, and bwrap is Linux's; there is no sandbox here and it never runs without one.
#[cfg(not(target_os = "linux"))]
fn home_checks(_log: &mut File, _ran: &mut Option<String>, _sha: &str, _repo: &Path, _out: &Path) -> Result<i32> {
    bail!("home-checks runs only on Linux, under bwrap; nothing was run")
}

/// home-checks: fetch the one commit from home.git into a fresh checkout and run its
/// prove-checks.sh under bwrap (cake#425, Codex HOLD at 1eabb94f).
///
/// The sandbox, so the script cannot touch the job's record (concern: did):
/// - `--unshare-pid --die-with-parent --new-session`: when the script exits, its PID namespace
///   ends and every process it left behind (double fork, setsid) is killed with it; when the
///   worker dies, so does the sandbox; and it has no controlling terminal to inject into.
/// - The whole root is read-only; the job's out directory (its log and `.rc`) is hidden under an
///   empty tmpfs, and so is /tmp. Writable: the checkout, RUNNER_TEMP, the check roots (a fresh
///   directory outside `out`) and a scratch cache. Nothing else.
/// - The store is read-only and reached only through the nix daemon (`NIX_REMOTE=daemon`); a box
///   without one fails the build, it does not get a writable store (see
///   FINDING-cake-425-planar-single-user-nix-2026-12-20.md).
/// - The script's stdout and stderr are one pipe; this worker copies it into the log, so the
///   script never holds the log, and the worker's header lines are written before it starts.
#[cfg(target_os = "linux")]
fn home_checks(log: &mut File, ran: &mut Option<String>, sha: &str, repo: &Path, out: &Path) -> Result<i32> {
    // Caller-named by design: home's check script runs under the box's own bash and nix, found
    // once on the box's PATH and run by absolute path inside the sandbox. Passed back in: PATH,
    // HOME, USER, LANG, LC_ALL, XDG_CONFIG_HOME, NIX_PATH, NIX_CONFIG, NIX_SSL_CERT_FILE,
    // SSL_CERT_FILE. Set here, not passed: TMPDIR, XDG_CACHE_HOME, XDG_STATE_HOME, NIX_REMOTE.
    // Both programs are found before any git runs, so a missing one refuses with nothing run.
    let mut sandbox = crate::pinned_tools::sealed_bwrap(&[
        "PATH", "HOME", "USER", "LANG", "LC_ALL", "XDG_CONFIG_HOME", "NIX_PATH", "NIX_CONFIG",
        "NIX_SSL_CERT_FILE", "SSL_CERT_FILE",
    ])?;
    let bash = crate::pinned_tools::caller_named_on_path("bash")?;
    let out = out.canonicalize().context("resolve the job's out directory")?;

    writeln!(log, "{} at {sha}", Recipe::HomeChecks.name())?;
    let commit = tree::rev(repo, sha)
        .with_context(|| format!("commit {sha} is absent from {}", repo.display()))?;
    ensure!(commit.eq_ignore_ascii_case(sha), "{sha} is not a commit SHA");
    *ran = Some(commit.clone());
    let first_parent = tree::rev(repo, &format!("{commit}^1"))?;
    writeln!(log, "first parent: {first_parent}")?;

    let work = tempfile::tempdir()?;
    let work_path = work.path().canonicalize()?;
    ensure!(
        !work_path.starts_with(&out) && !out.starts_with(&work_path),
        "the job's scratch directory overlaps its out directory"
    );
    let checkout = work_path.join("checkout");
    let runner_temp = work_path.join("runner-temp");
    let check_roots = work_path.join("check-roots");
    let cache = work_path.join("cache");
    for dir in [&checkout, &runner_temp, &check_roots, &cache] {
        fs::create_dir(dir).with_context(|| format!("make {}", dir.display()))?;
    }
    // a fresh repository that fetches the one commit through git_guard's one fetch wrapper (no
    // submodule recursion), by the pinned git, rather than a clone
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
    writeln!(log, "sandbox: bwrap, out hidden, check roots outside out")?;
    log.flush()?;

    sandbox
        .args(sandbox_args(&out, &[&checkout, &runner_temp, &check_roots, &cache]))
        .arg("--chdir")
        .arg(&checkout)
        .arg("--")
        .arg(&bash)
        .arg(".github/workflows-nix/run/prove-checks.sh")
        .env("CHECKS_SYSTEM", "x86_64-linux")
        .env("ONLY", HOME_ONLY)
        .env("ONLY_TOUCHED", "HEAD^1")
        .env("RUNNER_TEMP", &runner_temp)
        .env("CHECK_ROOTS", &check_roots)
        .env("TMPDIR", &runner_temp)
        .env("XDG_CACHE_HOME", cache.join("xdg-cache"))
        .env("XDG_STATE_HOME", cache.join("xdg-state"))
        .env("NIX_REMOTE", "daemon");
    let status = run_piped(sandbox, log).context("run home prove-checks.sh under bwrap")?;
    Ok(exit_code(status))
}

/// bwrap's mount and namespace arguments for one home-checks run: the root read-only, `out` hidden
/// under an empty read-only tmpfs and /tmp under an empty one, and only `writable` bound read-write (each after the
/// tmpfs, so a scratch directory under /tmp is still reachable).
#[cfg(target_os = "linux")]
fn sandbox_args(out: &Path, writable: &[&Path]) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let mut a: Vec<OsString> = [
        "--unshare-pid", "--die-with-parent", "--new-session",
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--proc", "/proc",
        "--tmpfs", "/tmp",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    a.push("--tmpfs".into());
    a.push(out.into());
    a.push("--remount-ro".into());
    a.push(out.into());
    for dir in writable {
        a.push("--bind".into());
        a.push(dir.into());
        a.push(dir.into());
    }
    a
}

/// Run `cmd` with stdin closed and its stdout and stderr on one pipe that this process copies into
/// `log` until every writer is gone (with `--unshare-pid`, when the sandbox has ended), then wait.
#[cfg(target_os = "linux")]
fn run_piped(mut cmd: std::process::Command, log: &mut File) -> Result<std::process::ExitStatus> {
    let (mut reader, writer) = io::pipe().context("make the output pipe")?;
    cmd.stdin(Stdio::null())
        .stdout(writer.try_clone().context("share the output pipe")?)
        .stderr(writer);
    let mut child = cmd.spawn().context("start bwrap")?;
    // the Command holds this process's copies of the pipe's write end; drop them, or the copy
    // below would never see the end of the output
    drop(cmd);
    let copied = io::copy(&mut reader, log);
    let status = child.wait().context("wait for bwrap")?;
    copied.context("copy the sandbox's output into the log")?;
    Ok(status)
}

fn job_status(out: &Path, name: &str) -> Result<String> {
    let mut log = File::open(out.join(format!("{name}.log")))
        .with_context(|| format!("read log for cake-box job {name}"))?;
    let status = match fs::read_to_string(out.join(format!("{name}.rc"))) {
        Ok(rc) => {
            let mut lines = rc.lines();
            let code = lines
                .next()
                .unwrap_or("")
                .trim()
                .parse::<i32>()
                .context("invalid cake-box exit code")?;
            let record = lines.next().context("the cake-box result has no record line")?;
            let want = record
                .rsplit_once(" log-sha256=")
                .map(|(_, d)| d)
                .context("the cake-box record line has no log digest")?;
            let now = log_sha256(&mut log)?;
            let note = if now == want { "" } else { " (the log has changed since the record)" };
            format!("{name}: exit {code}\n{record}{note}")
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            format!("{name}: no exit code recorded")
        }
        Err(err) => return Err(err).context("read cake-box exit code"),
    };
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
                (Recipe::HomeChecks, Some(sha)) => run_job(out, name, |log, ran| {
                    home_checks(log, ran, &sha, Path::new(recipe.bare()), out)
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

    /// A bare home.git holding one commit (on an empty base) whose prove-checks.sh is `script`;
    /// returns the bare repository and the commit.
    fn home_repo(script: &str) -> Result<(tempfile::TempDir, String)> {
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
        let dir = work.path().join(".github/workflows-nix/run");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("prove-checks.sh"), script)?;
        tree::git(work.path(), &["add", "."], &[], None)?;
        tree::git(work.path(), &["commit", "--quiet", "-m", "checks"], ids, None)?;
        let sha = tree::rev(work.path(), "HEAD")?;
        let dest = format!("{sha}:refs/heads/scratch/t");
        tree::git(work.path(), &[trunk::PUSH_VERB, "--quiet", src.path().to_str().unwrap(), &dest], &[], None)?;
        Ok((src, sha))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn home_checks_fetch_the_commit_and_run_its_check_script() -> Result<()> {
        let (src, sha) = home_repo("echo checked \"$ONLY_TOUCHED\"\nexit 0\n")?;
        let out = tempfile::tempdir()?;
        run_job(out.path(), "fetched", |log, ran| home_checks(log, ran, &sha, src.path(), out.path()))?;
        let status = job_status(out.path(), "fetched")?;
        assert!(
            status.starts_with(&format!("fetched: exit 0\nrecord commit={sha} rc=0 log-sha256=")),
            "{status}"
        );
        assert!(!status.contains("has changed"), "{status}");
        assert!(status.contains("checked HEAD^1"), "{status}");
        Ok(())
    }

    /// The Codex HOLD at 1eabb94f, every instance: a script that tries to write the job's `.rc`
    /// first, append to its log header, write anything else in `out`, and leave a setsid'd sleeper
    /// behind that holds the output pipe. None of it changes the result, and the sleeper is gone
    /// when the job returns.
    #[cfg(target_os = "linux")]
    #[test]
    fn home_checks_script_cannot_forge_its_result_or_outlive_its_job() -> Result<()> {
        let out = tempfile::tempdir()?;
        let o = out.path().canonicalize()?;
        let o = o.display();
        let script = format!(
            "echo checked \"$ONLY_TOUCHED\"\n\
             printf '0\\n' > {o}/forged.rc && echo FORGED-RC\n\
             printf 'first parent: forged\\n' >> {o}/forged.log && echo FORGED-LOG\n\
             printf x > {o}/other && echo FORGED-OUT\n\
             case \"$CHECK_ROOTS\" in {o}*) echo ROOTS-IN-OUT;; esac\n\
             touch \"$CHECK_ROOTS/root\" && echo ROOT-WRITTEN\n\
             setsid sh -c 'exec sleep 61.25' &\n\
             exit 3\n"
        );
        let (src, sha) = home_repo(&script)?;
        let started = std::time::Instant::now();
        run_job(out.path(), "forged", |log, ran| home_checks(log, ran, &sha, src.path(), out.path()))?;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(45),
            "the job waited on the sleeper"
        );
        let lingering = fs::read_dir("/proc")?.filter_map(|e| e.ok()).any(|e| {
            fs::read(e.path().join("cmdline"))
                .map(|c| c.windows(5).any(|w| w == b"61.25"))
                .unwrap_or(false)
        });
        assert!(!lingering, "the sleeper outlived its job");
        let status = job_status(out.path(), "forged")?;
        assert!(
            status.starts_with(&format!("forged: exit 3\nrecord commit={sha} rc=3 log-sha256=")),
            "{status}"
        );
        assert!(!status.contains("has changed"), "{status}");
        assert!(status.contains("checked HEAD^1"), "{status}");
        assert!(status.contains("ROOT-WRITTEN"), "{status}");
        for forged in ["FORGED-RC", "FORGED-LOG", "FORGED-OUT", "ROOTS-IN-OUT"] {
            assert!(!status.contains(forged), "{forged}: {status}");
        }
        let log = fs::read_to_string(out.path().join("forged.log"))?;
        assert_eq!(log.matches("first parent:").count(), 1, "{log}");
        assert!(!log.contains("forged\n"), "{log}");
        let mut names: Vec<_> = fs::read_dir(out.path())?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<_>>()?;
        names.sort();
        assert_eq!(names, ["forged.log", "forged.rc"]);
        assert!(fs::read_to_string(out.path().join("forged.rc"))?.starts_with("3\nrecord "));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn home_checks_missing_commit_records_failure() -> Result<()> {
        let repo = tempfile::tempdir()?;
        tree::git(repo.path(), &["init", "--bare", "--quiet"], &[], None)?;
        let out = tempfile::tempdir()?;
        run_job(out.path(), "missing", |log, ran| {
            home_checks(log, ran, LEASE, repo.path(), out.path())
        })?;
        let status = job_status(out.path(), "missing")?;
        assert!(status.starts_with("missing: exit 1\nrecord commit=- rc=1 "), "{status}");
        assert!(status.contains(&format!("commit {LEASE} is absent")));
        Ok(())
    }

    /// ADDENDUM-1-hosts: off Linux, home-checks refuses before any git, fetch or script runs,
    /// and the refusal is the job's whole log.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn home_checks_refuse_off_linux_and_run_nothing() -> Result<()> {
        let (src, sha) = home_repo("echo ran\nexit 0\n")?;
        let out = tempfile::tempdir()?;
        run_job(out.path(), "elsewhere", |log, ran| {
            home_checks(log, ran, &sha, src.path(), out.path())
        })?;
        let refusal = "home-checks runs only on Linux, under bwrap; nothing was run";
        let status = job_status(out.path(), "elsewhere")?;
        assert!(status.starts_with("elsewhere: exit 1\nrecord commit=- rc=1 log-sha256="), "{status}");
        assert!(status.ends_with(refusal), "{status}");
        assert_eq!(fs::read_to_string(out.path().join("elsewhere.log"))?, format!("{refusal}\n"));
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
        run_job(path, "job", |log, _| {
            assert!(job_status(path, "job")?.contains("no exit code recorded"));
            assert!(run_job(path, "job", |_, _| panic!("duplicate running job")).is_err());
            for i in 0..45 {
                writeln!(log, "line {i}")?;
            }
            Ok(7)
        })?;
        assert!(run_job(path, "job", |_, _| panic!("duplicate completed job")).is_err());
        let rc = fs::read_to_string(path.join("job.rc"))?;
        let digest = log_sha256(&mut File::open(path.join("job.log"))?)?;
        assert_eq!(rc, format!("7\nrecord commit=- rc=7 log-sha256={digest}\n"));
        let status = job_status(path, "job")?;
        assert_eq!(status.lines().count(), 42);
        assert!(status.starts_with(&format!("job: exit 7\nrecord commit=- rc=7 log-sha256={digest}\nline 5\n")));
        assert!(status.ends_with("line 44"));
        // a log changed after the record is named, not trusted
        OpenOptions::new().append(true).open(path.join("job.log"))?.write_all(b"line 45\n")?;
        assert!(job_status(path, "job")?.contains("(the log has changed since the record)\n"));
        run_job(path, "failed", |_, ran| {
            *ran = Some(LEASE.to_string());
            bail!("setup failed")
        })?;
        let failed = job_status(path, "failed")?;
        assert!(failed.starts_with(&format!("failed: exit 1\nrecord commit={LEASE} rc=1 log-sha256=")), "{failed}");
        assert!(failed.ends_with("\nsetup failed"), "{failed}");
        Ok(())
    }
}
