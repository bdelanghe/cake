//! The Clax cake-box destination, transport plans and fixed check recipe.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};

use crate::scratch::{self, Owner, Scratch};
use crate::{check, tree, trunk};

const BOX: &str = "work-goal1-claxbot-pay";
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

pub const USAGE: &str = "cake box push <ref> --lease <sha> [--apply]\n  cake box run <name> [--apply] -- clax-check\n  cake box status <name> [--apply]";

/// The run-owned scratch root under the worker's out directory: every job's work tree, cargo target and temp
/// files live in one directory here, owned by the job and removed when it ends (see [`scratch`]).
const SCRATCH: &str = "scratch";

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
    Ok(Plan { argv, apply })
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

fn clax_check(out: &Path, name: &str, log: &mut File) -> Result<i32> {
    let repo = Path::new(BARE);
    let commit = tree::rev(repo, ABSORB_REF)?;
    writeln!(log, "{RECIPE} on {ABSORB_REF} at {commit}")?;
    // One owner, one root: the work tree, cargo's target and every temp file of this job. Dropped when this
    // function returns, by any path; a killed job leaves it marked for `sweep`.
    let owned = Scratch::claim(
        &out.join(SCRATCH),
        &format!("{name}-"),
        &Owner::this_process(&format!("cake-box-job/{name}")),
    )?;
    writeln!(log, "scratch {}", owned.path().display())?;
    let work = owned.sub("tree")?;
    let target = owned.sub("target")?;
    let tmp = owned.sub("tmp")?;
    check::extract(repo, &commit, &work)?;
    for (program, args) in CHECKS {
        writeln!(log, "$ {program} {}", args.join(" "))?;
        let status = Command::new(program)
            .args(*args)
            .current_dir(&work)
            // set, never inherited: a CARGO_TARGET_DIR from the caller's shell would put the build outside the owner
            .env("CARGO_TARGET_DIR", &target)
            .env("TMPDIR", &tmp)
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

/// Ownerless scratch under the worker's scratch root: listed, and removed only with `--apply`.
fn sweep_report(root: &Path, apply: bool) -> Result<String> {
    let found = scratch::sweep(root, apply)?;
    let verb = if apply { "removed" } else { "would remove" };
    let mut lines: Vec<String> = found
        .iter()
        .map(|o| {
            format!(
                "{verb} {} (owner {} pid {} is gone)",
                o.path.display(),
                o.owner.activity,
                o.owner.pid
            )
        })
        .collect();
    lines.push(format!(
        "{} ownerless scratch under {}{}",
        found.len(),
        root.display(),
        if apply || found.is_empty() {
            ""
        } else {
            "; dry run, --apply removes"
        }
    ));
    Ok(lines.join("\n"))
}

pub fn worker(out: &Path, args: &[&str]) -> Result<Option<String>> {
    match args {
        ["run", name, RECIPE] => {
            let name = checked_name(name)?;
            run_job(out, name, |log| clax_check(out, name, log))?;
            Ok(None)
        }
        ["status", name] => job_status(out, checked_name(name)?).map(Some),
        ["sweep"] => sweep_report(&out.join(SCRATCH), false).map(Some),
        ["sweep", "--apply"] => sweep_report(&out.join(SCRATCH), true).map(Some),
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
        assert!(worker(Path::new("."), &["sweep", "--force"]).is_err());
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

    #[test]
    fn worker_sweep_is_dry_by_default_and_names_its_root() -> Result<()> {
        let out = tempfile::tempdir()?;
        let report = worker(out.path(), &["sweep"])?.context("a report")?;
        assert!(report.starts_with("0 ownerless scratch under "), "{report}");
        assert!(report.ends_with("/scratch"), "{report}");
        Ok(())
    }
}
