//! The Clax cake-box destination, transport plans and fixed check recipe.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};

use crate::scratch::{self, Lease, Owner, Scratch};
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

pub const USAGE: &str = "cake box push <ref> --lease <sha> [--apply]\n  cake box run <name> [--apply] -- clax-check\n  cake box run <name> [--apply] -- slice-gate <ref>...\n  cake box status <name> [--apply]";

/// The run-owned scratch root under the worker's out directory: every job's work tree, cargo target and temp
/// files live in one directory here, owned by the job and removed when it ends (see [`scratch`]).
const SCRATCH: &str = "scratch";

/// The slice gate: one Bazel invocation per ref (build, fmt, clippy and tests together), then the node deploy-lib
/// test. A pre-serve smoke test; the gate of record is clax PR CI. Ported from `slice-gate10.sh`.
const SLICE_GATE: &str = "slice-gate";
/// Long-lived state owned by an Operation, not by one run: `~/out/shared/<operation>/`. One run at a time holds it
/// (a [`Lease`]); it survives the run, bounded by its own cap.
const SHARED: &str = "shared";
/// Above this, the gate's warm Bazel output base is expunged before the run.
const GATE_CAP: u64 = 8 << 30;
/// A step does not start below this much free disk (KiB), as in the script.
const DISK_FLOOR_KIB: u64 = 900_000;
const MAX_REFS: usize = 8;
/// Bazel fetches nothing from GitHub on the box: the box reaches GitHub only through cake. A repository rule that
/// needs a download the repository cache lacks fails here instead of going out.
const BLOCKED_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "raw.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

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

fn run_plan(name: &str, recipe: &[&str], apply: bool) -> Result<Plan> {
    let name = checked_name(name)?;
    let mut argv: Vec<String> = [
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
    ]
    .into();
    argv.extend(recipe.iter().map(|w| (*w).to_owned()));
    Ok(Plan { argv, apply })
}

/// A ref the slice gate may check, as the bare repo names it: a full commit SHA, `absorb-wip`, or a branch whose
/// every `/`-separated part is a plain name (no `..`, no `:`, no leading `-`).
fn gate_ref(reference: &str) -> Result<String> {
    if reference.len() == 40 && reference.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(reference.to_owned());
    }
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    ensure!(
        branch.split('/').count() <= 4,
        "slice-gate ref {reference:?} is too deep"
    );
    for part in branch.split('/') {
        checked_name(part).with_context(|| format!("slice-gate ref {reference:?}"))?;
    }
    Ok(format!("refs/heads/{branch}"))
}

fn gate_refs(refs: &[&str]) -> Result<Vec<String>> {
    ensure!(
        (1..=MAX_REFS).contains(&refs.len()),
        "slice-gate takes 1 to {MAX_REFS} refs"
    );
    refs.iter().map(|r| gate_ref(r)).collect()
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
        ["run", name, "--", RECIPE] => run_plan(name, &[RECIPE], false),
        ["run", name, "--apply", "--", RECIPE] | ["run", name, "--", RECIPE, "--apply"] => {
            run_plan(name, &[RECIPE], true)
        }
        ["run", name, apply @ ("--" | "--apply"), rest @ ..] => {
            let apply = *apply == "--apply";
            let recipe = if apply {
                rest.strip_prefix(&["--"][..])
                    .with_context(|| format!("usage: {USAGE}"))?
            } else {
                rest
            };
            let [SLICE_GATE, refs @ ..] = recipe else {
                bail!("usage: {USAGE}")
            };
            gate_refs(refs)?;
            run_plan(name, recipe, apply)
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
            return Ok(exit_code(status));
        }
    }
    Ok(0)
}

fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(unix)]
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    #[cfg(not(unix))]
    let code = status.code().unwrap_or(1);
    code
}

/// The Bazel downloader config the gate passes: every GitHub host blocked.
fn downloader_config() -> String {
    BLOCKED_HOSTS
        .iter()
        .map(|h| format!("block {h}\n"))
        .collect()
}

/// The gate's Bazel argv for one ref: the output base is explicit (the Operation's warm base), never derived
/// from the work tree's path, so no tree can leave a base behind.
fn gate_bazel(output_base: &Path, downloader: &Path) -> Vec<String> {
    let mut argv = vec![
        "./tools/bazel".to_owned(),
        format!("--output_base={}", output_base.display()),
        "test".into(),
    ];
    argv.extend(
        [
            "--config=remote",
            "--remote_download_minimal",
            "--nobuild_runfile_links",
            "--disk_cache=",
            "--jobs=8",
        ]
        .map(str::to_owned),
    );
    argv.push(format!("--downloader_config={}", downloader.display()));
    argv.extend(
        [
            "--keep_going",
            "--config=fmt",
            "--config=clippy",
            "--test_output=errors",
            "--",
            "//crates/...",
            "//web:unit",
            "-//crates/clax-worker:clax_worker_wasm_shared",
        ]
        .map(str::to_owned),
    );
    argv
}

/// Free KiB on the filesystem holding `path`; `None` if `df` cannot say (the gate then stops: fail closed).
fn avail_kib(path: &Path) -> Option<u64> {
    let out = Command::new("df")
        .args(["--output=avail", "-k"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .last()?
        .trim()
        .parse()
        .ok()
}

/// One gate step at nice 10, its output in the job log; returns its exit code and seconds.
fn gate_step(log: &mut File, dir: &Path, tmp: &Path, argv: &[String]) -> Result<(i32, u64)> {
    writeln!(log, "$ {}", argv.join(" "))?;
    let t0 = Instant::now();
    let status = Command::new("nice")
        .args(["-n", "10"])
        .args(argv)
        .current_dir(dir)
        .env("TMPDIR", tmp)
        .env_remove("PLANAR_BOX")
        .env_remove("CARGO_TARGET_DIR")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .status()
        .with_context(|| format!("run {}", argv[0]))?;
    Ok((exit_code(status), t0.elapsed().as_secs()))
}

/// The slice gate over `refs` (already checked by [`gate_refs`]). Ownership:
/// - the warm Bazel output base and the work tree are `~/out/shared/slice-gate/`, owned by the slice-gate
///   Operation; this run holds its lease, and expunges the base first when it is over [`GATE_CAP`];
/// - the run's own temp files and downloader config are its scratch, dropped when it returns.
fn slice_gate(out: &Path, name: &str, refs: &[String], log: &mut File) -> Result<i32> {
    let repo = Path::new(BARE);
    let owner = Owner::this_process(&format!("cake-box-job/{name}"));
    let shared = out.join(SHARED).join(SLICE_GATE);
    let _lease = Lease::claim(&shared, &owner)?;
    let output_base = shared.join("bazel");
    let work = shared.join("tree");
    let owned = Scratch::claim(&out.join(SCRATCH), &format!("{name}-"), &owner)?;
    let tmp = owned.sub("tmp")?;
    let downloader = owned.path().join("downloader.cfg");
    fs::write(&downloader, downloader_config())?;
    writeln!(
        log,
        "{SLICE_GATE}: output base {}, scratch {}",
        output_base.display(),
        owned.path().display()
    )?;
    let main = tree::rev(repo, "refs/heads/main").ok();
    let bazel = gate_bazel(&output_base, &downloader);
    let mut summary = Vec::new();
    let mut worst = 0;
    let mut warm = false;
    for reference in refs {
        let Ok(commit) = tree::rev(repo, reference) else {
            summary.push(format!("{reference} checkout-failed"));
            worst = if worst == 0 { 1 } else { worst };
            continue;
        };
        match avail_kib(out) {
            Some(kib) if kib > DISK_FLOOR_KIB => {}
            kib => {
                summary.push(format!("STOP disk avail {kib:?}k"));
                worst = 3;
                break;
            }
        }
        if work.exists() {
            fs::remove_dir_all(&work).context("reset the gate's work tree")?;
        }
        fs::create_dir_all(&work)?;
        check::extract(repo, &commit, &work)?;
        if !warm {
            let used = scratch::size(&output_base).unwrap_or(0);
            if used > GATE_CAP {
                writeln!(
                    log,
                    "output base is {used} bytes, over the {GATE_CAP} cap: expunging"
                )?;
                let expunge = [
                    "./tools/bazel".to_owned(),
                    format!("--output_base={}", output_base.display()),
                    "clean".into(),
                    "--expunge".into(),
                ];
                gate_step(log, &work, &tmp, &expunge)?;
            }
            warm = true;
        }
        let mut line = format!("{reference} {}", &commit[..8]);
        for (step, argv) in [
            ("bazel", bazel.clone()),
            (
                "node",
                ["node", "--test", "crates/clax-worker/deploy-lib.test.mjs"]
                    .map(str::to_owned)
                    .to_vec(),
            ),
        ] {
            let (rc, secs) = gate_step(log, &work, &tmp, &argv)?;
            line.push_str(&format!(" {step}={rc}/{secs}s"));
            if rc != 0 && worst == 0 {
                worst = rc;
            }
        }
        if let Some(main) = &main {
            let diff = tree::git(repo, &["diff", main, &commit], &[], None).unwrap_or_default();
            let count = diff
                .lines()
                .filter(|l| l.starts_with('+') && l.to_ascii_lowercase().contains("tailscale"))
                .count();
            line.push_str(&format!(" tailscale={count}"));
        }
        summary.push(line);
    }
    if warm {
        let shutdown = [
            "./tools/bazel".to_owned(),
            format!("--output_base={}", output_base.display()),
            "shutdown".into(),
        ];
        gate_step(log, &work, &tmp, &shutdown)?;
    }
    writeln!(log, "summary:")?;
    for line in summary {
        writeln!(log, "{line}")?;
    }
    Ok(worst)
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
        ["run", name, SLICE_GATE, refs @ ..] => {
            let name = checked_name(name)?;
            let refs = gate_refs(refs)?;
            run_job(out, name, |log| slice_gate(out, name, &refs, log))?;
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
    fn slice_gate_runs_on_named_refs_only() -> Result<()> {
        let dry = plan(&[
            "run",
            "sg-1",
            "--",
            "slice-gate",
            "absorb-wip",
            "r9/stripe-only",
            LEASE,
        ])?;
        assert!(dry.is_dry_run());
        assert_eq!(
            dry.argv()[7..],
            [
                "cake",
                "__box-worker",
                "run",
                "sg-1",
                "slice-gate",
                "absorb-wip",
                "r9/stripe-only",
                LEASE
            ]
        );
        let apply = plan(&["run", "sg-1", "--apply", "--", "slice-gate", "pack-catalog"])?;
        assert!(!apply.is_dry_run());
        assert_eq!(
            apply.argv().last().map(String::as_str),
            Some("pack-catalog")
        );

        assert_eq!(gate_ref("absorb-wip")?, ABSORB_REF);
        assert_eq!(
            gate_ref("refs/heads/r9/usage-visible")?,
            "refs/heads/r9/usage-visible"
        );
        assert_eq!(gate_ref(LEASE)?, LEASE);
        for bad in [
            "../main",
            "r9/../x",
            "-x",
            "a:b",
            "a b",
            "r9//x",
            "",
            "a/b/c/d/e",
        ] {
            assert!(gate_ref(bad).is_err(), "{bad:?}");
            assert!(
                plan(&["run", "sg", "--", "slice-gate", bad]).is_err(),
                "{bad:?}"
            );
        }
        assert!(plan(&["run", "sg", "--", "slice-gate"]).is_err());
        assert!(
            plan(&[
                "run",
                "sg",
                "--",
                "slice-gate",
                "a",
                "b",
                "c",
                "d",
                "e",
                "f",
                "g",
                "h",
                "i"
            ])
            .is_err()
        );
        assert!(plan(&["run", "sg", "--apply", "slice-gate", "main"]).is_err());
        // the worker checks refs before it claims a log, a lease or a tree
        let out = tempfile::tempdir()?;
        assert!(worker(out.path(), &["run", "sg", "slice-gate"]).is_err());
        assert!(worker(out.path(), &["run", "sg", "slice-gate", "a;id"]).is_err());
        assert!(fs::read_dir(out.path())?.next().is_none());
        Ok(())
    }

    #[test]
    fn slice_gate_bazel_has_an_explicit_output_base_and_never_reaches_github() {
        let argv = gate_bazel(
            Path::new("/o/shared/slice-gate/bazel"),
            Path::new("/s/downloader.cfg"),
        );
        assert_eq!(
            argv[..3],
            [
                "./tools/bazel",
                "--output_base=/o/shared/slice-gate/bazel",
                "test"
            ]
        );
        assert!(argv.contains(&"--downloader_config=/s/downloader.cfg".to_owned()));
        assert!(argv.contains(&"--disk_cache=".to_owned()));
        assert!(argv.iter().all(|a| !a.contains("github")));
        let config = downloader_config();
        for host in [
            "github.com",
            "codeload.github.com",
            "objects.githubusercontent.com",
        ] {
            assert!(
                config.lines().any(|l| l == format!("block {host}")),
                "{host}"
            );
        }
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
