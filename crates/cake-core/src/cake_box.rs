//! The Clax cake-box destination, transport plans and fixed check recipe.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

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

pub const USAGE: &str = "cake box [--box <box>] push <ref> --lease <sha> [--apply]\n  cake box [--box <box>] run <name> [--apply] -- clax-check\n  cake box [--box <box>] status <name> [--apply]\n  <box>: work-goal1-claxbot-pay (the default) or a member of pool seats (seats-xxxx)";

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
        // pr/<name> is the form a clone's pre-push hook lets through ("only wip/bdelanghe and
        // cake's pr/* branches are pushed"); <name> gets the same check as scratch/<name>
        checked_name(
            branch
                .strip_prefix("scratch/")
                .or_else(|| branch.strip_prefix("pr/"))
                .context("expected absorb-wip, scratch/<name> or pr/<name>")?,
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
    argv.extend(trunk::push_args("cake box push", &push, trunk::ALWAYS)?);
    Ok(Plan { argv, apply })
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
        ["status", name] => status_plan(dest, name, false),
        ["status", name, "--apply"] => status_plan(dest, name, true),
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
    fn a_pr_branch_is_pushed_to_that_branch_and_no_other() -> Result<()> {
        for reference in ["pr/pay-sandbox-proof", "refs/heads/pr/pay-sandbox-proof"] {
            let push = plan(&[trunk::PUSH_VERB, reference, "--lease", LEASE])?;
            assert!(push.is_dry_run());
            let argv = push.argv();
            assert_eq!(
                argv[argv.len() - 1],
                "HEAD:refs/heads/pr/pay-sandbox-proof",
                "{reference}"
            );
            assert!(
                argv.contains(&format!(
                    "--force-with-lease=refs/heads/pr/pay-sandbox-proof:{LEASE}"
                )),
                "{argv:?}"
            );
        }
        let to_pool = plan(&[
            "--box",
            "seats-vqw7",
            trunk::PUSH_VERB,
            "pr/pay-sandbox-proof",
            "--lease",
            LEASE,
        ])?;
        assert_eq!(
            to_pool.argv().iter().rev().nth(1).map(String::as_str),
            Some("ssh://seats-vqw7@planar-jump/home/bobby/clax.git")
        );
        Ok(())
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
            "pr/",
            "pr/../main",
            "pr/a:b",
            "pr/a/b",
            "pr/-n",
            "pr/a b",
            "prx/a",
            "PR/a",
            "refs/heads/pr/../main",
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
