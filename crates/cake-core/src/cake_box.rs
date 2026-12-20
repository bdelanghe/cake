//! The cake-box destinations, transport plans and the two fixed recipes: the Clax check, and
//! `bazel test` of one repository's workspace.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};

use crate::{check, tree, trunk};

const BOX: &str = "work-goal1-claxbot-pay";
/// The Planar pool whose members (named `<POOL>-xxxx`) are the only other boxes `--box` may name.
/// Its one declaration in the mesh is the planar/ module of bdelanghe/infra; this name must match it.
const POOL: &str = "seats-small";
/// Planar names a member `<pool>-` plus four lowercase letters or digits; the length keeps the
/// pool's golden box (`seats-golden`), the removed pool `seats` and its old members
/// (`seats-xxxx`), and anything else under the prefix out of the set.
const MEMBER_SUFFIX_LEN: usize = 4;
const ROUTE: &str = "planar-jump";
const BARE: &str = "/home/bobby/clax.git";
const ABSORB_REF: &str = "refs/heads/absorb-wip";
const RECIPE: &str = "clax-check";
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

/// The home of the box's own user, where its bare repositories and its caches are.
const BOX_HOME: &str = "/home/bobby";
/// The second recipe: `bazel test` of every target of one repository's workspace, at one scratch
/// branch of that repository's bare repository on the box.
const BAZEL_TEST: &str = "bazel-test";
/// Where the actions run: on the Buildbarn workers (the workspace's own `--config=remote`), or on
/// the box with a cache that stays on the box.
const BAZEL_REMOTE: &str = "remote";
const BAZEL_LOCAL: &str = "local";
/// The config a workspace's own `.bazelrc` may define for a box run (what it must turn on to
/// build there). The recipe names it only when that file defines it.
const BAZEL_BOX_CONFIG: &str = "box";
/// What the box's environment passes to Bazel: where its own tools and its home are, and no more.
const BAZEL_PASS: &[&str] = &["PATH", "HOME", "USER", "TMPDIR", "LANG", "LC_ALL"];

pub const USAGE: &str = "cake box [--box <box>] push <ref> --lease <sha> [--apply]\n  cake box [--box <box>] push scratch/<name> --repo <repo> [--apply]\n  cake box [--box <box>] run <name> [--apply] -- clax-check\n  cake box [--box <box>] run <name> [--apply] -- bazel-test <repo> scratch/<name> remote|local\n  cake box [--box <box>] status <name> [--apply]\n  cake box [--box <box>] log <name> [--apply]\n  <box>: work-goal1-claxbot-pay (the default) or a member of pool seats-small (seats-small-xxxx)";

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

fn push_plan(dest: &str, reference: &str, lease: &str, apply: bool) -> Result<Plan> {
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
    let remote = format!("ssh://{}{BARE}", target(dest));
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

/// `scratch/<name>`, with or without `refs/heads/` before it: the only branches the Bazel recipe
/// reads and the `--repo` push writes.
fn scratch_branch(reference: &str) -> Result<&str> {
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    checked_name(
        branch
            .strip_prefix("scratch/")
            .context("expected scratch/<name>")?,
    )?;
    Ok(branch)
}

/// The bare repository of `repo` on the box: `<home>/<repo>.git`.
fn bare_of(repo: &str) -> Result<String> {
    Ok(format!("{BOX_HOME}/{}.git", checked_name(repo)?))
}

fn bazel_mode(mode: &str) -> Result<&str> {
    ensure!(
        mode == BAZEL_REMOTE || mode == BAZEL_LOCAL,
        "{BAZEL_TEST} runs {BAZEL_REMOTE} or {BAZEL_LOCAL}, not {mode:?}"
    );
    Ok(mode)
}

/// A plain push of the caller's `HEAD` to one scratch branch of `repo`'s bare repository on the
/// box: a new branch or a fast-forward, with no force and no lease in any form.
fn repo_push_plan(dest: &str, reference: &str, repo: &str, apply: bool) -> Result<Plan> {
    let branch = scratch_branch(reference)?;
    let remote = format!("ssh://{}{}", target(dest), bare_of(repo)?);
    let mut argv = vec!["git".into(), "-c".into(), "push.gpgSign=false".into()];
    argv.extend(trunk::named_plain_push_args(
        "cake box push",
        &remote,
        branch,
        "HEAD",
        trunk::ALWAYS,
    )?);
    Ok(Plan { argv, apply })
}

fn bazel_run_plan(
    dest: &str,
    name: &str,
    repo: &str,
    reference: &str,
    mode: &str,
    apply: bool,
) -> Result<Plan> {
    let name = checked_name(name)?;
    Ok(Plan::new(
        [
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
            BAZEL_TEST.into(),
            checked_name(repo)?.into(),
            scratch_branch(reference)?.into(),
            bazel_mode(mode)?.into(),
        ],
        apply,
    ))
}

fn log_plan(dest: &str, name: &str, apply: bool) -> Result<Plan> {
    Ok(Plan::new(
        ["ssh", "-T", &target(dest), "cake", WORKER, "log", checked_name(name)?].map(str::to_owned),
        apply,
    ))
}

fn run_plan(dest: &str, name: &str, apply: bool) -> Result<Plan> {
    let name = checked_name(name)?;
    Ok(Plan::new(
        [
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
            RECIPE.into(),
        ],
        apply,
    ))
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
        [trunk::PUSH_VERB, reference, "--lease", lease] => push_plan(dest, reference, lease, false),
        [trunk::PUSH_VERB, reference, "--lease", lease, "--apply"] => {
            push_plan(dest, reference, lease, true)
        }
        ["run", name, "--", RECIPE] => run_plan(dest, name, false),
        ["run", name, "--apply", "--", RECIPE] | ["run", name, "--", RECIPE, "--apply"] => {
            run_plan(dest, name, true)
        }
        [trunk::PUSH_VERB, reference, "--repo", repo] => {
            repo_push_plan(dest, reference, repo, false)
        }
        [trunk::PUSH_VERB, reference, "--repo", repo, "--apply"] => {
            repo_push_plan(dest, reference, repo, true)
        }
        ["run", name, "--", BAZEL_TEST, repo, reference, mode] => {
            bazel_run_plan(dest, name, repo, reference, mode, false)
        }
        ["run", name, "--apply", "--", BAZEL_TEST, repo, reference, mode]
        | ["run", name, "--", BAZEL_TEST, repo, reference, mode, "--apply"] => {
            bazel_run_plan(dest, name, repo, reference, mode, true)
        }
        ["status", name] => status_plan(dest, name, false),
        ["status", name, "--apply"] => status_plan(dest, name, true),
        ["log", name] => log_plan(dest, name, false),
        ["log", name, "--apply"] => log_plan(dest, name, true),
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

    // The exit code is recorded with whose it is. `ran`: the code the recipe's commands gave,
    // each having run to its end (0 when every one passed). `cake`: cake failed before or while
    // starting a command (no such program, an unknown branch, a failed extract), so no command's
    // own code exists; 1 is cake's, and the log's last line says why.
    let (code, whose) = match recipe(&mut log) {
        Ok(code) => (code, "ran"),
        Err(err) => {
            // Publish the failure even if the filesystem cannot append the diagnostic.
            let _ = writeln!(
                log,
                "cake-box: cake failed, so no command gave the job its exit code: {err:#}"
            );
            (1, "cake")
        }
    };
    writeln!(result, "{code} {whose}")?;
    result.persist_noclobber(rc)?;
    Ok(())
}

/// What the box's environment passes to the Clax checks' `node` and `cargo`.
const CLAX_PASS: &[&str] = &[
    "PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
    "CARGO_TARGET_DIR", "NODE_PATH",
];

/// Run each command in `dir`, in order, with its output in the job's log. The first that does not
/// succeed ends the run, and its exit code is the job's. A command is logged only once it is
/// found; a command that cannot be found or started is an error, never an exit code.
fn run_all(log: &mut File, dir: &Path, pass: &[&str], checks: &[(&str, &[&str])]) -> Result<i32> {
    for (program, args) in checks {
        // Caller-named by design: `node`, `cargo` and `bazel` are the box's own toolchain, found
        // once on the box's PATH and run by absolute path. Passed back in: the names in `pass`
        // (CLAX_PASS or BAZEL_PASS), and nothing else of the environment.
        let found = crate::pinned_tools::caller_named_on_path(program)?;
        writeln!(log, "$ {} {}", found.display(), args.join(" "))?;
        let status = crate::pinned_tools::caller_named(&found, pass)?
        .args(*args)
        .current_dir(dir)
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

fn clax_check(log: &mut File) -> Result<i32> {
    let repo = Path::new(BARE);
    let commit = tree::rev(repo, ABSORB_REF)?;
    writeln!(log, "{RECIPE} on {ABSORB_REF} at {commit}")?;
    let work = tempfile::tempdir()?;
    check::extract(repo, &commit, work.path())?;
    run_all(log, work.path(), CLAX_PASS, CHECKS)
}

/// Whether a workspace's own `.bazelrc` defines the config [`BAZEL_BOX_CONFIG`]: a line whose
/// first word is `<command>:box`. Imported files are not read.
fn names_box_config(bazelrc: &str) -> bool {
    bazelrc.lines().any(|line| {
        line.split_whitespace()
            .next()
            .and_then(|first| first.split_once(':'))
            .is_some_and(|(command, config)| {
                !command.is_empty()
                    && command.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
                    && config == BAZEL_BOX_CONFIG
            })
    })
}

/// The one Bazel command of the recipe: every target of the workspace, with the output of each
/// failing test in the job's log. `remote` names the workspace's own `--config=remote`; `local`
/// names no remote at all and keeps a cache on the box. The output base is one per repository,
/// outside the snapshot, and the server leaves soon after the run.
fn bazel_args(repo: &str, mode: &str, box_config: bool) -> Vec<String> {
    let mut args = vec![
        format!("--output_base={BOX_HOME}/.cache/cake-box/bazel-out/{repo}"),
        "--max_idle_secs=5".to_string(),
        "test".to_string(),
    ];
    if box_config {
        args.push(format!("--config={BAZEL_BOX_CONFIG}"));
    }
    if mode == BAZEL_REMOTE {
        args.push("--config=remote".to_string());
    } else {
        args.push(format!("--disk_cache={BOX_HOME}/.cache/cake-box/bazel-disk"));
    }
    args.extend(["--test_output=errors", "--", "//..."].map(String::from));
    args
}

fn bazel_test(log: &mut File, repo: &str, reference: &str, mode: &str) -> Result<i32> {
    let bare = bare_of(repo)?;
    let bare = Path::new(&bare);
    let full = format!("refs/heads/{}", scratch_branch(reference)?);
    let mode = bazel_mode(mode)?;
    let commit = tree::rev(bare, &full)?;
    writeln!(log, "{BAZEL_TEST} ({mode}) of {repo} on {full} at {commit}")?;
    let work = tempfile::tempdir()?;
    check::extract(bare, &commit, work.path())?;
    let bazelrc = match fs::read_to_string(work.path().join(".bazelrc")) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).context("read the workspace's .bazelrc"),
    };
    fs::create_dir_all(format!("{BOX_HOME}/.cache/cake-box"))?;
    let args = bazel_args(repo, mode, names_box_config(&bazelrc));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_all(log, work.path(), BAZEL_PASS, &[("bazel", args.as_slice())])
}

/// The job's exit code, or that none is recorded, and then the end of its log: at most `lines`
/// lines of its last `bytes` bytes.
fn job_tail(out: &Path, name: &str, bytes: u64, lines: usize) -> Result<String> {
    let status = match fs::read_to_string(out.join(format!("{name}.rc"))) {
        Ok(rc) => {
            let mut words = rc.split_whitespace();
            let code = words
                .next()
                .unwrap_or_default()
                .parse::<i32>()
                .context("invalid cake-box exit code")?;
            let whose = match (words.next(), words.next()) {
                (Some("ran"), None) => "the command's own",
                (Some("cake"), None) => "cake's own; the log's last line says why",
                (None, _) => "whose is not recorded",
                _ => bail!("invalid cake-box exit code {:?}", rc.trim()),
            };
            format!("{name}: exit {code}, {whose}")
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            format!("{name}: no exit code recorded")
        }
        Err(err) => return Err(err).context("read cake-box exit code"),
    };
    let mut log = File::open(out.join(format!("{name}.log")))
        .with_context(|| format!("read log for cake-box job {name}"))?;
    let start = log.metadata()?.len().saturating_sub(bytes);
    log.seek(SeekFrom::Start(start))?;
    let mut read = Vec::new();
    log.take(bytes).read_to_end(&mut read)?;
    let text = String::from_utf8_lossy(&read);
    let tail: Vec<_> = text.lines().rev().take(lines).collect();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    Ok(format!("{status}\n{tail}"))
}

fn job_status(out: &Path, name: &str) -> Result<String> {
    job_tail(out, name, 16 * 1024, 40)
}

/// As [`job_status`], with enough of the log to hold a failing test's own output.
fn job_log(out: &Path, name: &str) -> Result<String> {
    job_tail(out, name, 256 * 1024, 4000)
}

pub fn worker(out: &Path, args: &[&str]) -> Result<Option<String>> {
    match args {
        ["run", name, RECIPE] => {
            run_job(out, checked_name(name)?, clax_check)?;
            Ok(None)
        }
        ["run", name, BAZEL_TEST, repo, reference, mode] => {
            // every word is checked before the job claims its log
            let name = checked_name(name)?;
            let (repo, reference, mode) = (
                checked_name(repo)?,
                scratch_branch(reference)?,
                bazel_mode(mode)?,
            );
            run_job(out, name, |log| bazel_test(log, repo, reference, mode))?;
            Ok(None)
        }
        ["status", name] => job_status(out, checked_name(name)?).map(Some),
        ["log", name] => job_log(out, checked_name(name)?).map(Some),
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

    #[test]
    fn box_names_a_pool_member_or_the_cake_box_and_nothing_else() -> Result<()> {
        let push = plan(&[
            "--box",
            "seats-small-vqw7",
            trunk::PUSH_VERB,
            "scratch/run-1",
            "--lease",
            LEASE,
        ])?;
        assert_eq!(
            push.argv().iter().rev().nth(1).map(String::as_str),
            Some("ssh://seats-small-vqw7@planar-jump/home/bobby/clax.git")
        );
        let run = plan(&["--box", "seats-small-vqw7", "run", "c-1", "--", "clax-check"])?;
        assert_eq!(run.argv()[2], "seats-small-vqw7@planar-jump");
        let status = plan(&["--box", "seats-small-vqw7", "status", "c-1", "--apply"])?;
        assert!(!status.is_dry_run());
        assert_eq!(status.argv()[2], "seats-small-vqw7@planar-jump");
        let default = plan(&["--box", BOX, "status", "c-1"])?;
        assert_eq!(default.argv(), plan(&["status", "c-1"])?.argv());
        for dest in [
            "seats-small-",
            "seats-small",
            "seats-small-ABCD",
            "seats-small-a_b1",
            "seats-small-a1b2-c3d4",
            "seats-smalla1b2",
            "seats-golden",
            "seats-small-abc",
            "seats-small-abcde",
            "seats-a1b2",
            "seats",
            "clax-golden-small",
            "work-goal1-claxbot-pay2",
            "seats-small-a;id",
            "seats-small-../x",
            "-oProxyCommand=id",
            "planar-jump",
        ] {
            assert!(plan(&["--box", dest, "status", "c-1"]).is_err(), "{dest}");
        }
        assert!(plan(&["--box", "seats-small-vqw7", "--box", BOX, "status", "c-1"]).is_err());
        assert!(plan(&["status", "c-1", "--box", "seats-small-vqw7"]).is_err());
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
        assert_eq!(fs::read_to_string(path.join("job.rc"))?, "7 ran\n");
        let status = job_status(path, "job")?;
        assert_eq!(status.lines().count(), 41);
        assert!(status.starts_with("job: exit 7, the command's own\nline 5\n"));
        assert!(status.ends_with("line 44"));
        run_job(path, "failed", |_| bail!("setup failed"))?;
        assert_eq!(
            job_status(path, "failed")?,
            "failed: exit 1, cake's own; the log's last line says why\n\
             cake-box: cake failed, so no command gave the job its exit code: setup failed"
        );
        // A command that is not on the box's PATH is cake's failure, never an exit code of its
        // own, and it is not logged as a command that ran.
        let no_args: &[&str] = &[];
        run_job(path, "missing", |log| {
            run_all(log, path, &[], &[("cake-box-no-such-program", no_args)])
        })?;
        let missing = job_status(path, "missing")?;
        assert!(missing.starts_with("missing: exit 1, cake's own; "), "{missing}");
        assert!(!missing.contains("$ "), "{missing}");
        assert_eq!(fs::read_to_string(path.join("missing.rc"))?, "1 cake\n");
        // An exit code recorded before whose it is was written down is not said to be anyone's.
        fs::write(path.join("old.rc"), "3\n")?;
        fs::write(path.join("old.log"), "x\n")?;
        assert_eq!(job_status(path, "old")?, "old: exit 3, whose is not recorded\nx");
        for odd in ["3 bazel\n", "3 ran cake\n", "ran\n"] {
            fs::write(path.join("odd.rc"), odd)?;
            fs::write(path.join("odd.log"), "x\n")?;
            assert!(job_status(path, "odd").is_err(), "{odd:?}");
        }
        Ok(())
    }

    #[test]
    fn a_repo_push_is_plain_to_one_scratch_branch_of_that_repos_bare_repository() -> Result<()> {
        let dry = plan(&[trunk::PUSH_VERB, "scratch/run-1", "--repo", "cake"])?;
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        assert!(dry.is_dry_run());
        let apply = plan(&[
            "--box",
            "seats-small-vqw7",
            trunk::PUSH_VERB,
            "refs/heads/scratch/run-1",
            "--repo",
            "cake",
            "--apply",
        ])?;
        assert!(!apply.is_dry_run());
        assert_eq!(
            apply.argv(),
            [
                "git",
                "-c",
                "push.gpgSign=false",
                "-c",
                "core.fsmonitor=false",
                trunk::PUSH_VERB,
                "-q",
                "--no-recurse-submodules",
                "--no-follow-tags",
                "--",
                "ssh://seats-small-vqw7@planar-jump/home/bobby/cake.git",
                "HEAD:refs/heads/scratch/run-1",
            ]
        );
        assert_eq!(dry.argv()[..10], apply.argv()[..10]);
        // no force and no lease in any form
        for word in dry.argv().iter().chain(apply.argv()) {
            assert!(!word.contains("force") && !word.contains("lease") && !word.starts_with('+'), "{word}");
        }
        for (branch, repo) in [
            ("absorb-wip", "cake"),
            ("main", "cake"),
            ("scratch/../main", "cake"),
            ("scratch/a:b", "cake"),
            ("wip/bdelanghe", "cake"),
            ("scratch/run-1", "../clax"),
            ("scratch/run-1", "a/b"),
            ("scratch/run-1", "-x"),
            ("scratch/run-1", ""),
        ] {
            assert!(
                plan(&[trunk::PUSH_VERB, branch, "--repo", repo]).is_err(),
                "{branch} {repo}"
            );
        }
        // a lease and a repository are two forms, never one
        assert!(plan(&[trunk::PUSH_VERB, "scratch/run-1", "--repo", "cake", "--lease", LEASE]).is_err());
        assert!(plan(&[trunk::PUSH_VERB, "scratch/run-1", "--lease", LEASE, "--repo", "cake"]).is_err());
        Ok(())
    }

    #[test]
    fn a_bazel_run_and_a_log_read_send_one_fixed_remote_command() -> Result<()> {
        let expected = [
            "ssh",
            "-T",
            "seats-small-vqw7@planar-jump",
            "session",
            "start",
            "cake-box-t-1",
            "--",
            "cake",
            "__box-worker",
            "run",
            "t-1",
            "bazel-test",
            "cake",
            "scratch/run-1",
            "local",
        ];
        let dry = plan(&["--box", "seats-small-vqw7", "run", "t-1", "--", "bazel-test", "cake", "scratch/run-1", "local"])?;
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        assert_eq!(dry.argv(), expected);
        for apply in [
            &["--box", "seats-small-vqw7", "run", "t-1", "--apply", "--", "bazel-test", "cake", "refs/heads/scratch/run-1", "local"][..],
            &["--box", "seats-small-vqw7", "run", "t-1", "--", "bazel-test", "cake", "scratch/run-1", "local", "--apply"][..],
        ] {
            let plan = plan(apply)?;
            assert!(!plan.is_dry_run());
            assert_eq!(plan.argv(), expected);
        }
        let remote = plan(&["run", "t-2", "--", "bazel-test", "home", "scratch/x", "remote"])?;
        assert_eq!(remote.argv()[11..], ["bazel-test", "home", "scratch/x", "remote"]);
        assert_eq!(
            plan(&["log", "t-1", "--apply"])?.argv(),
            ["ssh", "-T", "work-goal1-claxbot-pay@planar-jump", "cake", "__box-worker", "log", "t-1"]
        );
        assert!(plan(&["log", "t-1"])?.is_dry_run());
        for bad in [
            &["run", "t-1", "--", "bazel-test", "cake", "scratch/run-1"][..],
            &["run", "t-1", "--", "bazel-test", "cake", "scratch/run-1", "cache"][..],
            &["run", "t-1", "--", "bazel-test", "cake", "scratch/run-1", "local", "//:one"][..],
            &["run", "t-1", "--", "bazel-test", "cake", "main", "local"][..],
            &["run", "t-1", "--", "bazel-test", "cake", "absorb-wip", "local"][..],
            &["run", "t-1", "--", "bazel-test", "cake", "scratch/a;id", "local"][..],
            &["run", "t-1", "--", "bazel-test", "../cake", "scratch/run-1", "local"][..],
            &["run", "t-1", "--", "bazel-test", "a b", "scratch/run-1", "local"][..],
            &["run", "a;id", "--", "bazel-test", "cake", "scratch/run-1", "local"][..],
            &["run", "t-1", "--", "bazel", "test", "//..."][..],
            &["log", "../out"][..],
            &["log", "t-1", "--full"][..],
        ] {
            assert!(plan(bad).is_err(), "{bad:?}");
        }
        // the worker checks every word again, before a job claims its log
        let out = tempfile::tempdir()?;
        for bad in [
            &["run", "job", "bazel-test", "cake", "main", "local"][..],
            &["run", "job", "bazel-test", "../cake", "scratch/run-1", "local"][..],
            &["run", "job", "bazel-test", "cake", "scratch/run-1", "shell"][..],
            &["run", "job", "bazel-test", "cake", "scratch/run-1"][..],
            &["log", "../job"][..],
        ] {
            assert!(worker(out.path(), bad).is_err(), "{bad:?}");
        }
        assert_eq!(fs::read_dir(out.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn the_bazel_command_is_fixed_but_for_where_it_runs_and_the_workspaces_own_box_config() {
        assert_eq!(
            bazel_args("cake", "remote", false),
            [
                "--output_base=/home/bobby/.cache/cake-box/bazel-out/cake",
                "--max_idle_secs=5",
                "test",
                "--config=remote",
                "--test_output=errors",
                "--",
                "//...",
            ]
        );
        assert_eq!(
            bazel_args("home", "local", true),
            [
                "--output_base=/home/bobby/.cache/cake-box/bazel-out/home",
                "--max_idle_secs=5",
                "test",
                "--config=box",
                "--disk_cache=/home/bobby/.cache/cake-box/bazel-disk",
                "--test_output=errors",
                "--",
                "//...",
            ]
        );
        // local names no remote of any kind
        assert!(bazel_args("cake", "local", true).iter().all(|a| !a.contains("remote")));
        for yes in [
            "common:box --repo_env=X=1",
            "# a comment\n  test:box --jobs=2\n",
            "build --x\nbuild:box --y",
        ] {
            assert!(names_box_config(yes), "{yes}");
        }
        for no in [
            "",
            "# common:box --x",
            "common:boxed --x",
            "common --config=box",
            "common:cargo --repo_env=X=1",
            ":box --x",
            "try-import %workspace%/user.bazelrc",
        ] {
            assert!(!names_box_config(no), "{no}");
        }
    }

    #[test]
    fn a_log_read_holds_more_of_the_log_than_a_status_read() -> Result<()> {
        let out = tempfile::tempdir()?;
        let path = out.path();
        run_job(path, "job", |log| {
            for i in 0..300 {
                writeln!(log, "line {i}")?;
            }
            Ok(3)
        })?;
        assert_eq!(job_status(path, "job")?.lines().count(), 41);
        let whole = job_log(path, "job")?;
        assert_eq!(whole.lines().count(), 301);
        assert!(
            whole.starts_with("job: exit 3, the command's own\nline 0\n")
                && whole.ends_with("line 299")
        );
        assert_eq!(worker(path, &["log", "job"])?, Some(whole));
        Ok(())
    }
}
