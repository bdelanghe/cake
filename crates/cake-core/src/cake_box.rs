//! The Clax cake-box destination, transport plans and the fixed job script (cake_box.sh).

use anyhow::{Context, Result, bail, ensure};

use crate::trunk;

const BOX: &str = "work-goal1-claxbot-pay";
const ROUTE: &str = "planar-jump";
const BARE: &str = "/home/bobby/clax.git";
const RECIPE: &str = "clax-check";

pub const USAGE: &str = "cake box push <ref> --lease <sha> [--apply]\n  cake box run <name> --commit <sha> -- clax-check [--apply]\n  cake box status <name> [--apply]\n  cake box stop <name> [--apply]";

/// One command of a plan. `may_fail` marks a step whose failure the plan goes on past, such as ending a session
/// that already ended.
#[derive(Debug, PartialEq)]
pub struct Step {
    pub argv: Vec<String>,
    /// The fixed box script, written to the command's stdin; none for git and `session` lines.
    pub stdin: Option<&'static str>,
    pub may_fail: bool,
}

#[derive(Debug)]
pub struct Plan {
    steps: Vec<Step>,
    apply: bool,
}

impl Plan {
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn is_dry_run(&self) -> bool {
        !self.apply
    }

    pub fn execute(&self, mut transport: impl FnMut(&Step) -> Result<()>) -> Result<()> {
        if self.apply {
            for step in &self.steps {
                match transport(step) {
                    Err(err) if !step.may_fail => return Err(err),
                    _ => {}
                }
            }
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
        steps: vec![Step {
            argv,
            stdin: None,
            may_fail: false,
        }],
        apply,
    })
}

/// The box side of run, status and stop: one fixed script, sent to `bash -s` over stdin.
pub const SCRIPT: &str = include_str!("cake_box.sh");
/// The box user's home, where the script keeps each job's files (`out/<name>.{log,rc,pid,job}`).
const HOME: &str = "/home/bobby";

fn checked_sha(sha: &str) -> Result<&str> {
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "--commit requires a full 40-digit lowercase Git SHA"
    );
    Ok(sha)
}

fn ssh(words: &[&str], stdin: Option<&'static str>, may_fail: bool) -> Step {
    let mut argv: Vec<String> = ["ssh", "-T", &target()].map(str::to_owned).into();
    argv.extend(words.iter().map(|w| (*w).to_owned()));
    Step {
        argv,
        stdin,
        may_fail,
    }
}

/// `bash -s -- <words>` on the box, reading the fixed script.
fn script(words: &[&str]) -> Step {
    ssh(
        &[&["bash", "-s", "--"], words].concat(),
        Some(SCRIPT),
        false,
    )
}

/// Planar's ssh front runs a `session` line itself; the box has no `session` program, so it is a step of its own.
fn session(words: &[&str], may_fail: bool) -> Step {
    ssh(&[&["session"], words].concat(), None, may_fail)
}

fn job_plan(op: &str, name: &str, commit: Option<&str>, apply: bool) -> Result<Plan> {
    let name = checked_name(name)?;
    let id = format!("cake-box-{name}");
    let steps = match (op, commit) {
        ("run", Some(commit)) => {
            let commit = checked_sha(commit)?;
            let job = format!("{HOME}/out/{name}.job");
            vec![
                script(&["prepare", name, commit]),
                session(&["start", &id, "--", "bash", &job, name, commit], false),
            ]
        }
        ("status", None) => vec![script(&["status", name])],
        ("stop", None) => vec![script(&["stop", name]), session(&["kill", &id], true)],
        _ => bail!("usage: {USAGE}"),
    };
    Ok(Plan { steps, apply })
}

pub fn plan(args: &[&str]) -> Result<Plan> {
    let apply = args.last() == Some(&"--apply");
    let words = if apply { &args[..args.len() - 1] } else { args };
    match words {
        [trunk::PUSH_VERB, reference, "--lease", lease] => push_plan(reference, lease, apply),
        ["run", name, "--commit", commit, "--", RECIPE] => {
            job_plan("run", name, Some(commit), apply)
        }
        [op @ ("status" | "stop"), name] => job_plan(op, name, None, apply),
        _ => bail!("usage: {USAGE}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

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
        assert_eq!(apply.steps(), dry.steps());
        apply.execute(|step| {
            assert_eq!(step.stdin, None);
            assert_eq!(
                step.argv,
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
    fn run_status_and_stop_send_the_fixed_script_and_session_lines_through_the_jumphost()
    -> Result<()> {
        let ssh = |words: &[&str]| -> Vec<String> {
            [&["ssh", "-T", "work-goal1-claxbot-pay@planar-jump"], words]
                .concat()
                .iter()
                .map(|w| (*w).to_owned())
                .collect()
        };
        let script = |words: &[&str]| Step {
            argv: ssh(&[&["bash", "-s", "--"], words].concat()),
            stdin: Some(SCRIPT),
            may_fail: false,
        };
        let session = |words: &[&str], may_fail| Step {
            argv: ssh(&[&["session"], words].concat()),
            stdin: None,
            may_fail,
        };
        let dry = plan(&["run", "clax-check-1", "--commit", LEASE, "--", "clax-check"])?;
        dry.execute(|_| panic!("a dry run must never call the transport"))?;
        assert!(dry.is_dry_run());
        let job = "/home/bobby/out/clax-check-1.job";
        for (words, expected) in [
            (
                vec![
                    "run",
                    "clax-check-1",
                    "--commit",
                    LEASE,
                    "--",
                    "clax-check",
                    "--apply",
                ],
                vec![
                    script(&["prepare", "clax-check-1", LEASE]),
                    session(
                        &[
                            "start",
                            "cake-box-clax-check-1",
                            "--",
                            "bash",
                            job,
                            "clax-check-1",
                            LEASE,
                        ],
                        false,
                    ),
                ],
            ),
            (
                vec!["status", "clax-check-1", "--apply"],
                vec![script(&["status", "clax-check-1"])],
            ),
            (
                vec!["stop", "clax-check-1", "--apply"],
                vec![
                    script(&["stop", "clax-check-1"]),
                    session(&["kill", "cake-box-clax-check-1"], true),
                ],
            ),
        ] {
            let mut sent = Vec::new();
            plan(&words)?.execute(|step| {
                sent.push(step.argv.clone());
                Ok(())
            })?;
            assert_eq!(plan(&words)?.steps(), expected, "{words:?}");
            assert_eq!(
                sent,
                expected.iter().map(|s| s.argv.clone()).collect::<Vec<_>>()
            );
        }
        assert_eq!(
            dry.steps()[0].argv,
            script(&["prepare", "clax-check-1", LEASE]).argv
        );
        Ok(())
    }

    #[test]
    fn a_failed_step_stops_the_plan_unless_it_may_fail() -> Result<()> {
        let mut sent = 0;
        plan(&["stop", "job", "--apply"])?.execute(|step| {
            sent += 1;
            if step.may_fail {
                bail!("no such session")
            } else {
                Ok(())
            }
        })?;
        assert_eq!(sent, 2);
        let mut sent = 0;
        let run = plan(&[
            "run",
            "job",
            "--commit",
            LEASE,
            "--",
            "clax-check",
            "--apply",
        ])?;
        assert!(
            run.execute(|_| {
                sent += 1;
                bail!("commit is not on the box")
            })
            .is_err()
        );
        assert_eq!(sent, 1, "no session starts after a failed prepare");
        Ok(())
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
        for name in ["../out", "-n", "a;id", "a|id", "a b", "$(id)"] {
            assert!(
                plan(&["run", name, "--commit", LEASE, "--", "clax-check"]).is_err(),
                "{name}"
            );
            assert!(plan(&["status", name]).is_err(), "{name}");
            assert!(plan(&["stop", name]).is_err(), "{name}");
        }
        for commit in [
            "HEAD",
            "absorb-wip",
            &LEASE[..12],
            &LEASE.to_uppercase(),
            "a;id",
        ] {
            assert!(
                plan(&["run", "job", "--commit", commit, "--", "clax-check"]).is_err(),
                "{commit}"
            );
        }
        assert!(plan(&["run", "job", "--", "clax-check"]).is_err());
        assert!(plan(&["run", "job", "--commit", LEASE, "--", "node", "--test"]).is_err());
        assert!(plan(&["exec", "job"]).is_err());
    }

    /// A box stand-in: a bare repository in HOME, a `session` that plays Planar's ssh front (it maps /home/bobby to
    /// HOME), and `node` and `cargo` that say what they were asked. FAKE_BOX_HOLD keeps a job running in the background.
    struct FakeBox {
        dir: tempfile::TempDir,
        commit: String,
    }

    const FAKE_SESSION: &str = r#"echo "$*" >>"$HOME/session.calls"
bg=$HOME/session.bg
case $1 in
start)
  shift 3
  set -- "${@//\/home\/bobby/$HOME}"
  if [ -n "${FAKE_BOX_HOLD:-}" ]; then "$@" & echo $! >"$bg"; else "$@"; fi
  ;;
kill)
  [ -e "$bg" ] || { echo "no session $2" >&2; exit 1; }
  pkill -P "$(cat "$bg")"; kill "$(cat "$bg")"; rm -f "$bg"
  ;;
esac
"#;

    impl FakeBox {
        fn new() -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let bin = root.join("bin");
            std::fs::create_dir_all(&bin)?;
            for (name, body) in [
                ("session", FAKE_SESSION),
                (
                    "node",
                    "[ -z \"${FAKE_BOX_HOLD:-}\" ] || exec sleep 30\necho node ran \"$PWD\" \"$CARGO_TARGET_DIR\"\n",
                ),
                (
                    "cargo",
                    "echo cargo \"$@\"\n[ \"$1\" != test ] || exit \"${FAKE_CARGO_TEST_RC:-0}\"\n",
                ),
            ] {
                let path = bin.join(name);
                std::fs::write(&path, format!("#!/bin/bash\n{body}"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
                }
            }
            let git = |args: &[&str]| -> Result<String> {
                let out = Command::new("git")
                    .args(args)
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@t")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@t")
                    .output()?;
                ensure!(
                    out.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                Ok(String::from_utf8(out.stdout)?.trim().to_owned())
            };
            let src = root.join("src");
            let src = src.to_str().context("utf-8 temp path")?;
            git(&["init", "-q", src])?;
            std::fs::write(root.join("src/README"), "clax\n")?;
            git(&["-C", src, "add", "README"])?;
            git(&[
                "-C",
                src,
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "c",
            ])?;
            let commit = git(&["-C", src, "rev-parse", "HEAD"])?;
            let bare = root.join("clax.git");
            git(&[
                "clone",
                "-q",
                "--bare",
                src,
                bare.to_str().context("utf-8 temp path")?,
            ])?;
            Ok(Self { dir, commit })
        }

        fn home(&self) -> &Path {
            self.dir.path()
        }

        /// Applies a plan here: each step's words after `ssh -T <box>` run in HOME, with the step's stdin.
        /// Returns whether the plan finished and everything the steps printed.
        fn apply(&self, words: &[&str], env: &[(&str, &str)]) -> Result<(bool, String)> {
            use std::io::Write;
            let mut text = String::new();
            let finished = plan(&[words, &["--apply"]].concat())?.execute(|step| {
                assert_eq!(
                    step.argv[..3],
                    ["ssh", "-T", "work-goal1-claxbot-pay@planar-jump"]
                );
                let path = format!(
                    "{}:{}",
                    self.home().join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                );
                let mut child = Command::new(&step.argv[3])
                    .args(&step.argv[4..])
                    .env("HOME", self.home())
                    .env("PATH", path)
                    .envs(env.iter().copied())
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()?;
                let mut stdin = child.stdin.take().context("stdin")?;
                stdin.write_all(step.stdin.unwrap_or("").as_bytes())?;
                drop(stdin);
                let out = child.wait_with_output()?;
                text.push_str(&String::from_utf8_lossy(&out.stdout));
                text.push_str(&String::from_utf8_lossy(&out.stderr));
                ensure!(out.status.success(), "{:?} failed", step.argv);
                Ok(())
            });
            Ok((finished.is_ok(), text))
        }
    }

    #[test]
    fn script_runs_the_pinned_commit_reports_it_and_refuses_reuse() -> Result<()> {
        let fake = FakeBox::new()?;
        let commit = fake.commit.clone();
        let run = |name: &str, commit: &str, env: &[(&str, &str)]| {
            fake.apply(&["run", name, "--commit", commit, "--", "clax-check"], env)
        };
        let (ok, text) = run("job-1", &commit, &[])?;
        assert!(ok, "{text}");
        let (ok, status) = fake.apply(&["status", "job-1"], &[])?;
        assert!(ok, "{status}");
        assert!(status.starts_with("job-1: exit 0\n"), "{status}");
        assert!(
            status.contains(&format!("clax-check on {commit}")),
            "{status}"
        );
        assert!(status.contains("$ cargo check --locked"), "{status}");
        assert!(
            status.contains("cargo test --locked -p clax-server --test api_clax_admin_payments")
        );
        let out = fake.home().join("out");
        let ran = format!(
            "node ran {} {}",
            out.join("job-1.tree").display(),
            out.join("clax-target").display()
        );
        assert!(status.contains(&ran), "{status}");
        assert!(
            !out.join("job-1.tree").exists(),
            "the job removes its own tree"
        );

        let (ok, again) = run("job-1", &commit, &[])?;
        assert!(!ok && again.contains("already exists"), "{again}");
        let (ok, stop) = fake.apply(&["stop", "job-1"], &[])?;
        assert!(
            ok && stop.contains("already finished with exit 0"),
            "{stop}"
        );

        assert!(run("job-2", &commit, &[("FAKE_CARGO_TEST_RC", "3")])?.0);
        assert!(
            fake.apply(&["status", "job-2"], &[])?
                .1
                .starts_with("job-2: exit 3\n")
        );

        let (ok, text) = run("job-3", &"0".repeat(40), &[])?;
        assert!(!ok && text.contains("cake box push it first"), "{text}");
        let calls = std::fs::read_to_string(fake.home().join("session.calls"))?;
        assert!(
            !calls.contains("cake-box-job-3"),
            "no session for a commit the box lacks: {calls}"
        );
        let (ok, text) = fake.apply(&["status", "job-3"], &[])?;
        assert!(!ok && text.contains("no cake-box job job-3"), "{text}");
        Ok(())
    }

    #[test]
    fn script_reports_a_running_job_and_stops_it() -> Result<()> {
        let fake = FakeBox::new()?;
        let commit = fake.commit.clone();
        let hold = [("FAKE_BOX_HOLD", "1")];
        let (ok, text) = fake.apply(
            &["run", "held", "--commit", &commit, "--", "clax-check"],
            &hold,
        )?;
        assert!(ok, "{text}");
        let pid = fake.home().join("out/held.pid");
        for _ in 0..100 {
            if pid.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let (_, status) = fake.apply(&["status", "held"], &[])?;
        assert!(status.starts_with("held: running\n"), "{status}");
        let (ok, stop) = fake.apply(&["stop", "held"], &[])?;
        assert!(ok && stop.contains("held: stopped"), "{stop}");
        let calls = std::fs::read_to_string(fake.home().join("session.calls"))?;
        assert!(calls.contains("kill cake-box-held"), "{calls}");
        let (_, status) = fake.apply(&["status", "held"], &[])?;
        assert!(status.starts_with("held: exit 143\n"), "{status}");
        assert!(status.contains("stopped by cake box stop"), "{status}");
        // stopping again finds the recorded exit and a session that is gone
        let (ok, again) = fake.apply(&["stop", "held"], &[])?;
        assert!(
            ok && again.contains("already finished with exit 143"),
            "{again}"
        );
        Ok(())
    }
}
