//! The Clax cake-box destination, transport plans and fixed check recipe.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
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
/// The one `pr/` branch a box push may write: the pay sandbox fold the pay lane proves on the
/// cake-box. A widening past it (another name, a pattern, another box) is a new sign.
const PAY_PR_BRANCH: &str = "pr/pay-sandbox-fold6";
/// The `--expect` that says the pay branch does not exist yet.
const NEW_REF_LEASE: &str = "0000000000000000000000000000000000000000";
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

pub const USAGE: &str = "cake box [--box <box>] push <ref> --lease <sha> [--apply]\n  cake box push pr/pay-sandbox-fold6 --expect <sha or forty zeroes> --commit <sha> [--approval <id>] [--apply]\n    (--apply needs --approval: the 12-hex id of one unspent cake-box-push/v1 sign naming exactly that box, ref, expect and commit)\n  cake box [--box <box>] run <name> [--apply] -- clax-check\n  cake box [--box <box>] status <name> [--apply]\n  <box>: work-goal1-claxbot-pay (the default) or a member of pool seats (seats-xxxx)";

/// The executor name a box push spends its sign under (`chitin intent verify --consume`).
const CONSUMER: &str = "cake-box-push";
const BLOCK_HEAD: &str = "cake-box-push/v1";
const BLOCK_END: &str = "end cake-box-push/v1";
const BLOCK_OPERATION: &str = "box-push";

/// The pay push a plan names: the one branch, from `expect` to `commit`, under `approval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayPush {
    pub expect: String,
    pub commit: String,
    pub approval: Option<String>,
}

#[derive(Debug)]
pub struct Plan {
    argv: Vec<String>,
    apply: bool,
    pay: Option<PayPush>,
}

impl Plan {
    fn new<const N: usize>(argv: [String; N], apply: bool) -> Self {
        Self {
            argv: argv.into(),
            apply,
            pay: None,
        }
    }

    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    pub fn is_dry_run(&self) -> bool {
        !self.apply
    }

    /// The pay push this plan is, if it is one: applied only by [`apply_pay_push`].
    pub fn pay(&self) -> Option<&PayPush> {
        self.pay.as_ref()
    }

    pub fn execute(&self, transport: impl FnOnce(&[String]) -> Result<()>) -> Result<()> {
        if self.apply {
            ensure!(
                self.pay.is_none(),
                "{PAY_PR_BRANCH} moves only under a spent cake-box-push sign (apply_pay_push); nothing was sent"
            );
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

fn is_commit_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_approval_id(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The cake-box's bare repository, the only remote the binary gives [`apply_pay_push`].
pub fn pay_remote() -> String {
    format!("ssh://{}{BARE}", target(BOX))
}

/// The configuration every git a pay push runs gets on its command line. `-c` beats every file
/// git reads, so whatever a configuration file says:
/// - no hook runs (`core.hooksPath` names no directory), and no fsmonitor program;
/// - no askpass program and no credential helper runs;
/// - nothing signs the push (`gpg.program` is never started), and no push option goes along;
/// - no transport but the remote's own: `protocol.allow=never`, then `protocol.<scheme>.allow`
///   for the one scheme [`pay_remote`] uses (ssh), or `file` for a local test remote.
///
/// `url.<base>.insteadOf` and `pushInsteadOf` have no fixed key a `-c` could reset, and neither
/// has `include.path` or `includeIf`. Those are closed by where the push runs, not here:
/// [`apply_pay_push`] pushes from a private repository it makes itself, with git's system and
/// global files cut off (`GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_GLOBAL=/dev/null`) and no
/// `GIT_CONFIG_*` in git's environment, so the only configuration git reads is `git init`'s
/// and this list.
const PAY_GIT_CONFIG: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.askPass=",
    "credential.helper=",
    "push.gpgSign=false",
    "push.pushOption=",
    "protocol.allow=never",
];

fn pay_git_config(remote: &str) -> Vec<String> {
    let scheme = if remote.starts_with("ssh://") { "ssh" } else { "file" };
    PAY_GIT_CONFIG
        .iter()
        .map(|kv| kv.to_string())
        .chain([format!("protocol.{scheme}.allow=always")])
        .flat_map(|kv| ["-c".to_string(), kv])
        .collect()
}

/// The push of `commit` over `expect` to `remote`, as `--porcelain`, so the push's own status
/// line says what it did to the ref ([`porcelain_status`]).
///
/// The lease is exactly `expect`, or create-only (`--force-with-lease=<ref>:`, git's form for
/// "the ref must not exist") when `expect` is forty zeroes.
///
/// The source is `<commit>^{commit}`, and the destination is the full `refs/heads/...` name. git
/// matches a push source against local ref names first and reads it as an object name only when
/// no ref matches. No ref name can hold `^`, so no ref matches this source, whatever refs appear
/// after the check. git then reads a full 40-hex name as that object id before it tries any ref.
/// The push also runs in a private repository that has no refs at all ([`apply_pay_push`]).
/// So no name is resolved locally between the object check and the push, and a ref created in
/// that window (E1) cannot change what is sent.
fn pay_argv(remote: &str, expect: &str, commit: &str) -> Result<Vec<String>> {
    let source = format!("{commit}^{{commit}}");
    let lease = if expect == NEW_REF_LEASE { "" } else { expect };
    let push = trunk::Push {
        remote,
        branch: PAY_PR_BRANCH,
        lease,
        source: &source,
    };
    let mut argv = vec!["git".to_string()];
    argv.extend(pay_git_config(remote));
    argv.extend(trunk::porcelain_push_args("cake box push", &push, trunk::ALWAYS)?);
    Ok(argv)
}

/// `pr/pay-sandbox-fold6` and nothing else under `pr/`: only to the cake-box itself, and only from
/// exactly the commit `--expect` names (forty zeroes: the branch does not exist yet) to exactly the
/// commit `--commit` names, never `HEAD`. `--expect` is the lease. There is no deletion and no
/// push without the lease. A dry run prints the push; `--apply` needs `--approval`, and the push
/// then runs only through [`apply_pay_push`], under one spent cake-box-push/v1 sign.
fn pay_push_plan(
    dest: &str,
    branch: &str,
    expect: &str,
    commit: &str,
    approval: Option<&str>,
    apply: bool,
) -> Result<Plan> {
    ensure!(
        branch == PAY_PR_BRANCH,
        "the only pr/ branch a box push writes is {PAY_PR_BRANCH}, not {branch:?}"
    );
    ensure!(
        dest == BOX,
        "{PAY_PR_BRANCH} is pushed only to {BOX}, not {dest:?}"
    );
    ensure!(
        is_commit_id(expect),
        "--expect takes the full 40-hex commit id in lowercase that the box holds for {PAY_PR_BRANCH} now (forty zeroes: none yet), the one the sign names"
    );
    ensure!(
        is_commit_id(commit) && commit != NEW_REF_LEASE,
        "--commit takes the full 40-hex commit id in lowercase, the one the sign names"
    );
    ensure!(
        commit != expect,
        "--commit and --expect name the same commit: there is nothing to move"
    );
    if let Some(id) = approval {
        ensure!(
            is_approval_id(id),
            "--approval takes the sign's 12 lowercase hex id, not {id:?}; nothing was sent"
        );
    }
    ensure!(
        !apply || approval.is_some(),
        "--apply needs --approval <12 lowercase hex>: {PAY_PR_BRANCH} moves only under one cake-box-push/v1 sign; nothing was sent and no sign was read"
    );
    Ok(Plan {
        argv: pay_argv(&pay_remote(), expect, commit)?,
        apply,
        pay: Some(PayPush {
            expect: expect.into(),
            commit: commit.into(),
            approval: approval.map(str::to_owned),
        }),
    })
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
    argv.extend(trunk::push_args("cake box push", &push, trunk::ALWAYS)?);
    Ok(Plan {
        argv,
        apply,
        pay: None,
    })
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
        [trunk::PUSH_VERB, reference, "--expect", expect, "--commit", commit, rest @ ..] => {
            let (approval, apply) = match rest {
                [] => (None, false),
                ["--apply"] => (None, true),
                ["--approval", id] => (Some(*id), false),
                ["--approval", id, "--apply"] => (Some(*id), true),
                _ => bail!("usage: {USAGE}"),
            };
            pay_push_plan(dest, reference, expect, commit, approval, apply)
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

/// The programs and files a pay push runs with, each an absolute path. The binary resolves them
/// once, from fixed places (main.rs `box_pay_fixed`), never from PATH or any environment
/// variable; tests give stand-ins. [`apply_pay_push`] refuses a path that is not absolute, so
/// nothing is looked up on PATH while it runs.
pub struct PayTools<'a> {
    pub git: &'a Path,
    pub ssh: &'a Path,
    pub chitin: &'a Path,
    /// the ssh client configuration (`ssh -F`): where the box's route (`planar-jump`) is named
    pub ssh_config: &'a Path,
    /// the one known-hosts file the box's host key is checked against
    pub known_hosts: &'a Path,
}

/// Where [`apply_pay_push`] runs. The binary fixes every field: the current directory,
/// [`pay_remote`], the [`PayTools`], the account's home and chitin's state directory under it
/// (from the user database, not `$HOME`), a scratch directory, Bobby and the system clock.
/// Tests put local bare repositories and stand-ins here. Nothing on the command line or in the
/// environment changes the remote, the box, the ref, a program or a state directory: every child
/// starts from an empty environment ([`Run::child`]).
pub struct PayEnv<'a> {
    /// the local repository the commit's objects are read from (absolute)
    pub repo: &'a Path,
    /// the box's bare repository
    pub remote: &'a str,
    pub tools: &'a PayTools<'a>,
    /// HOME for chitin (git gets a fresh, empty one)
    pub home: &'a Path,
    /// chitin's state directory, which holds approved/<id>.json; chitin is told it explicitly
    pub chitin_state: &'a Path,
    /// where the push's private repository is made (never TMPDIR)
    pub scratch: &'a Path,
    /// the one signer whose sign moves the branch
    pub signer: &'a str,
    /// unix seconds now, compared with the block's `expires`; read at the verify, again just
    /// before the spend and again just before the push
    pub clock: &'a dyn Fn() -> u64,
}

/// PATH for every child: the fixed ssh's own directory (an ssh `ProxyJump` starts `ssh` through
/// /bin/sh, so it finds that same ssh), then the system's. Never the caller's PATH.
const SYSTEM_PATH: &str = "/usr/bin:/bin";

/// The environment-free children of one pay push, and the private repository it pushes from.
struct Run<'r> {
    env: &'r PayEnv<'r>,
    /// `GIT_SSH_COMMAND`: the fixed ssh, with the fixed config and known hosts
    ssh: String,
    path: String,
    /// git's HOME: an empty directory of this run's
    git_home: PathBuf,
    /// a bare repository with no refs, borrowing the worktree's objects (alternates)
    private: PathBuf,
    _dir: tempfile::TempDir,
}

fn shell_word(p: &Path) -> Result<String> {
    let s = p.to_str().context("a fixed path is not UTF-8")?;
    ensure!(
        !s.contains(['\'', '\n']),
        "the fixed path {s:?} holds a quote or a newline"
    );
    Ok(format!("'{s}'"))
}

impl<'r> Run<'r> {
    /// Checks every path is absolute, then makes the run's scratch directory under
    /// `env.scratch`: git's empty HOME and the private repository.
    fn new(env: &'r PayEnv<'r>) -> Result<Self> {
        let t = env.tools;
        for (what, p) in [
            ("git", t.git),
            ("ssh", t.ssh),
            ("chitin", t.chitin),
            ("the ssh config", t.ssh_config),
            ("the known-hosts file", t.known_hosts),
            ("the repository", env.repo),
            ("chitin's HOME", env.home),
            ("chitin's state directory", env.chitin_state),
            ("the scratch directory", env.scratch),
        ] {
            ensure!(
                p.is_absolute(),
                "{what} {} is not an absolute path; a pay push looks nothing up on PATH",
                p.display()
            );
        }
        let ssh_dir = t.ssh.parent().context("ssh has no directory")?;
        let ssh_dir = ssh_dir.to_str().context("ssh's directory is not UTF-8")?;
        ensure!(!ssh_dir.contains(':'), "ssh's directory {ssh_dir:?} holds a colon");
        let ssh = format!(
            "{} -F {} -o UserKnownHostsFile={} -o GlobalKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes -o BatchMode=yes -o ControlMaster=no -o ControlPath=none -o ForwardAgent=no -o ClearAllForwardings=yes -o PermitLocalCommand=no -o UpdateHostKeys=no",
            shell_word(t.ssh)?,
            shell_word(t.ssh_config)?,
            shell_word(t.known_hosts)?,
        );
        let dir = tempfile::Builder::new()
            .prefix("cake-box-push-")
            .tempdir_in(env.scratch)
            .with_context(|| format!("make a scratch directory in {}", env.scratch.display()))?;
        let git_home = dir.path().join("home");
        fs::create_dir(&git_home)?;
        let private = dir.path().join("push.git");
        Ok(Run {
            env,
            ssh,
            path: format!("{ssh_dir}:{SYSTEM_PATH}"),
            git_home,
            private,
            _dir: dir,
        })
    }

    /// `program` with an empty environment plus PATH, HOME and the C locale: nothing the caller's
    /// environment holds reaches it.
    fn child(&self, program: &Path, home: &Path) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", &self.path)
            .env("HOME", home)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        c
    }

    /// git with no system or global configuration, no prompt, the fixed ssh, and nothing else
    /// from the environment.
    fn git_bare(&self) -> Command {
        let mut c = self.child(self.env.tools.git, &self.git_home);
        c.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", &self.ssh)
            .env("GIT_SSH_VARIANT", "ssh");
        c
    }

    /// [`Run::git_bare`] with [`PAY_GIT_CONFIG`] on the command line.
    fn git(&self) -> Command {
        let mut c = self.git_bare();
        c.args(pay_git_config(self.env.remote));
        c
    }

    /// chitin with its state directory and HOME set explicitly, and nothing else.
    fn chitin(&self) -> Command {
        let mut c = self.child(self.env.tools.chitin, self.env.home);
        c.env("CHITIN_STATE_DIR", self.env.chitin_state);
        c
    }

    /// git in the worktree (`-C repo`), for reading only.
    fn in_repo(&self, args: &[&str]) -> Result<String> {
        let mut c = self.git();
        c.arg("-C").arg(self.env.repo).args(args);
        git_output(c, args)
    }

    /// git in the private repository.
    fn in_private(&self, args: &[&str]) -> Result<String> {
        let mut c = self.git();
        c.arg("--git-dir").arg(&self.private).args(args);
        git_output(c, args)
    }

    /// The private repository: `git init --bare` with no template (so no hooks), its objects
    /// borrowed from the worktree through `objects/info/alternates`, and no refs. The push runs
    /// here, so the worktree's configuration (`insteadOf`, `include`, `remote.*`, hooks) is never
    /// read by the push, and no local ref exists that a push source could name.
    fn make_private(&self) -> Result<()> {
        let objects = self.in_repo(&["rev-parse", "--path-format=absolute", "--git-path", "objects"])?;
        let objects = objects.trim_end_matches('\n');
        ensure!(
            Path::new(objects).is_absolute() && !objects.contains('\n'),
            "the worktree's object directory {objects:?} is not one absolute path"
        );
        let mut init = self.git();
        init.args(["-c", "init.defaultBranch=none", "init", "--bare", "-q", "--template="])
            .arg(&self.private);
        git_output(init, &["init"])?;
        let info = self.private.join("objects/info");
        fs::create_dir_all(&info)?;
        fs::write(info.join("alternates"), format!("{objects}\n"))?;
        Ok(())
    }
}

fn git_output(mut c: Command, args: &[&str]) -> Result<String> {
    let out = c.output().context("run git")?;
    ensure!(
        out.status.success(),
        "git {} finished with {}: {}",
        args.join(" "),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    String::from_utf8(out.stdout).context("git's answer is not UTF-8")
}

/// What chitin answered to `intent verify --json`.
#[derive(Debug)]
struct Verdict {
    exit_ok: bool,
    ok: bool,
    id: Option<String>,
    signer: Option<String>,
    text_sha256: Option<String>,
    authorizes: Option<bool>,
    executor: Option<String>,
    outcome: Option<String>,
    /// the ledger chitin spends in; only [`crate::chitin_ledger::LEDGER`] is taken
    ledger: Option<String>,
    /// chitin's own parse of the block; chitin#273 sends one on every verdict that verifies,
    /// and [`chitin_agrees`] refuses a verdict without it
    block: Option<serde_json::Value>,
    reason: String,
}

/// Refuses unless chitin's answer names chitin#273's one ledger ([`crate::chitin_ledger`], the
/// check cake land and cake pr open call too; never a fallback) and carries a `block` that is
/// the one cake read from the same text ([`block_fields`]). chitin#273 returns a top-level `block`
/// on every verdict that verifies, so an answer without one (missing or null) is refused, as
/// cake land and cake pr open refuse it. Cake's own parse stays the check; chitin's must agree with it.
fn chitin_agrees(v: &Verdict, text: &str, which: &str) -> Result<()> {
    crate::chitin_ledger::require(v.ledger.as_deref(), which)?;
    let theirs = v.block.as_ref().with_context(|| {
        format!("chitin's {which} carries no block; chitin#273 returns one on every verdict that verifies")
    })?;
    let ours = block_fields(text)?;
    let same = theirs.as_object().is_some_and(|t| {
        t.len() == ours.len()
            && ours.iter().all(|(k, mine)| match (t.get(k.as_str()), k.as_str()) {
                (Some(serde_json::Value::String(s)), _) => s == mine,
                // chitin may give expires as unix seconds
                (Some(serde_json::Value::Number(n)), "expires") => {
                    n.as_u64().is_some_and(|n| utc_seconds(mine) == Some(n))
                }
                _ => false,
            })
    });
    ensure!(
        same,
        "chitin's {which} reads the block as {theirs}, and cake reads it as {}",
        serde_json::Value::Object(
            ours.iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect()
        )
    );
    Ok(())
}

/// The block's fields as cake reads them, key to value, from a text [`parse_block`] took.
fn block_fields(text: &str) -> Result<Vec<(String, String)>> {
    parse_block(text)?;
    let lines: Vec<&str> = text.split('\n').collect();
    // chitin#273 names the block's kind beside its seven lines (src/signed-block.ts): "box-push"
    let mut fields = vec![("kind".to_string(), "box-push".to_string())];
    for l in &lines[lines.len() - 8..lines.len() - 1] {
        fields.push(
            l.split_once(": ")
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .with_context(|| format!("the block line {l:?} has no `key: value`"))?,
        );
    }
    Ok(fields)
}

fn chitin_verdict(run: &Run, id: &str, commit: &str, consume: bool) -> Result<Verdict> {
    let mut cmd = run.chitin();
    // the subject is the commit only: "expect: E" in the text would match git:E too
    cmd.args(["intent", "verify", id, "--subject", &format!("git:{commit}")]);
    if consume {
        cmd.args(["--consume", CONSUMER]);
    }
    let out = cmd
        .arg("--json")
        .output()
        .with_context(|| format!("run {} intent verify", run.env.tools.chitin.display()))?;
    let detail = || {
        let m = if out.stderr.is_empty() { &out.stdout } else { &out.stderr };
        format!("{}: {}", out.status, String::from_utf8_lossy(m).trim())
    };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .with_context(|| format!("chitin's verdict cannot be read ({})", detail()))?;
    let s = |key: &str| v[key].as_str().map(str::to_owned);
    Ok(Verdict {
        exit_ok: out.status.success(),
        ok: v["ok"].as_bool() == Some(true),
        id: s("id"),
        signer: s("signer"),
        text_sha256: s("text_sha256"),
        authorizes: v["authorizes"].as_bool(),
        executor: v["consumed"]["executor"].as_str().map(str::to_owned),
        outcome: s("outcome"),
        ledger: s("ledger"),
        block: v.get("block").filter(|b| !b.is_null()).cloned(),
        reason: s("reason").unwrap_or_else(detail),
    })
}

/// The signed text chitin stored for `id` (`<state>/approved/<id>.json`, `frame.text`), the
/// same record `chitin approve` writes. It is trusted only when its digest is the verdict's.
fn approved_text(state: &Path, id: &str) -> Result<String> {
    let path = state.join("approved").join(format!("{id}.json"));
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("parse {}", path.display()))?;
    ensure!(
        record["id"].as_str() == Some(id),
        "the approval record at {} does not name {id}",
        path.display()
    );
    record["frame"]["text"]
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("no signed text in {}", path.display()))
}

/// A `cake-box-push/v1` block, read strictly.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    approval: String,
    expect: String,
    commit: String,
    expires: u64,
}

/// `YYYY-MM-DDTHH:MM:SSZ` as unix seconds; `None` for anything else.
fn utc_seconds(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        s.get(r)
            .filter(|d| d.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|d| d.parse().ok())
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days_in = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&mo) || d < 1 || d > days_in[(mo - 1) as usize] || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    // days since 1970-01-01 (Howard Hinnant's days_from_civil)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3_600 + mi * 60 + se).ok()
}

/// The block at the very end of `text`: nine lines, the fields once each in order, nothing after
/// the end line (not even a newline), and no other `cake-box-push/` or `cake-land/` mention.
fn parse_block(text: &str) -> Result<Block> {
    ensure!(!text.contains("cake-land/"), "the text mentions cake-land/");
    ensure!(
        text.matches("cake-box-push/").count() == 2,
        "the text mentions cake-box-push/ outside its one block"
    );
    let lines: Vec<&str> = text.split('\n').collect();
    ensure!(lines.len() >= 9, "the text is too short to end in a block");
    let block = &lines[lines.len() - 9..];
    ensure!(
        block[8] == BLOCK_END,
        "the text does not end with the line `{BLOCK_END}` (nothing may follow it)"
    );
    ensure!(
        block[0] == BLOCK_HEAD,
        "the block does not start with `{BLOCK_HEAD}`, or has a line too many or too few"
    );
    let keys = ["approval", "operation", "box", "ref", "expect", "commit", "expires"];
    let mut v = Vec::with_capacity(keys.len());
    for (line, key) in block[1..8].iter().zip(keys) {
        let value = line
            .strip_prefix(key)
            .and_then(|r| r.strip_prefix(": "))
            .with_context(|| format!("the block line {line:?} is not `{key}: <value>`"))?;
        ensure!(
            !value.is_empty() && !value.contains(char::is_whitespace),
            "the block's {key} {value:?} is empty or holds whitespace"
        );
        v.push(value);
    }
    let [approval, operation, bx, reference, expect, commit, expires] = v[..] else {
        unreachable!("seven keys")
    };
    ensure!(is_approval_id(approval), "the block's approval {approval:?} is not 12 lowercase hex");
    ensure!(operation == BLOCK_OPERATION, "the block's operation is {operation:?}, not {BLOCK_OPERATION}");
    ensure!(bx == BOX, "the block's box is {bx:?}, not {BOX}");
    let want_ref = format!("refs/heads/{PAY_PR_BRANCH}");
    ensure!(reference == want_ref, "the block's ref is {reference:?}, not {want_ref}");
    ensure!(is_commit_id(expect), "the block's expect {expect:?} is not 40 lowercase hex");
    ensure!(
        is_commit_id(commit) && commit != NEW_REF_LEASE && commit != expect,
        "the block's commit {commit:?} is not 40 lowercase hex, other than zeroes and expect"
    );
    let expires_at = utc_seconds(expires)
        .with_context(|| format!("the block's expires {expires:?} is not YYYY-MM-DDTHH:MM:SSZ"))?;
    Ok(Block {
        approval: approval.into(),
        expect: expect.into(),
        commit: commit.into(),
        expires: expires_at,
    })
}

/// What the box holds at the pay branch before the spend (`git ls-remote`, from the private
/// repository), `None` when it is absent. This is the one remote read a pay push makes. It only
/// ever refuses, so that a push that cannot go does not spend the sign; it never says the push
/// moved anything ([`porcelain_status`] does).
fn box_holds(run: &Run) -> Result<Option<String>> {
    let remote = run.env.remote;
    ensure!(
        !remote.is_empty() && !remote.starts_with('-'),
        "{remote:?} is not a remote"
    );
    let want = format!("refs/heads/{PAY_PR_BRANCH}");
    let listed = run.in_private(&["ls-remote", remote, &want])?;
    let held: Vec<&str> = listed
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, name)| *name == want)
        .map(|(oid, _)| oid)
        .collect();
    match held[..] {
        [] => Ok(None),
        [oid] => Ok(Some(oid.to_owned())),
        _ => bail!("the box lists {want} more than once"),
    }
}

/// `commit` names a commit in the local repository by object id only: no local ref (full or
/// short name, or any name git would try for it) is named like it, and
/// `rev-parse --verify --end-of-options <commit>^{commit}` gives exactly it. A worktree that
/// holds such a decoy is refused outright, though the push itself no longer reads the worktree's
/// refs (it runs in the private repository, see [`pay_argv`]).
fn local_commit_only(run: &Run, commit: &str) -> Result<()> {
    let repo = run.env.repo;
    let git_out = |_: &Path, args: &[&str]| run.in_repo(args);
    let dwim = [
        commit.to_string(),
        format!("refs/{commit}"),
        format!("refs/tags/{commit}"),
        format!("refs/heads/{commit}"),
        format!("refs/remotes/{commit}"),
        format!("refs/remotes/{commit}/HEAD"),
    ];
    for line in git_out(repo, &["for-each-ref", "--format=%(refname)%09%(refname:short)"])?.lines() {
        let (full, short) = line.split_once('\t').unwrap_or((line, ""));
        ensure!(
            full != commit && short != commit && !dwim.iter().any(|d| d == full),
            "the local ref {full} is named like the commit {commit}, so git could push it instead"
        );
    }
    // a file in the git directory itself (like HEAD) is the first name git tries
    let top = git_out(repo, &["rev-parse", "--git-path", commit])?;
    let top = repo.join(top.trim_end_matches('\n'));
    ensure!(
        !top.exists(),
        "{} in the git directory is named like the commit {commit}",
        top.display()
    );
    let peeled = format!("{commit}^{{commit}}");
    let got = git_out(repo, &["rev-parse", "--verify", "--end-of-options", &peeled])
        .with_context(|| format!("{commit} is not a commit in the local repository"))?;
    ensure!(
        got.trim_end_matches('\n') == commit,
        "{peeled} resolves to {}, not {commit}",
        got.trim()
    );
    Ok(())
}

/// The one status line git printed for `want` with `push --porcelain`
/// (`<flag>\t<from>:<to>\t<summary>`): its flag and summary. No line for `want`, two of them, or
/// a line for any other ref is an error, since this push was for that one ref only. The `To`
/// and `Done` lines have no tab and are skipped.
fn porcelain_status(stdout: &str, want: &str) -> Result<(char, String)> {
    let mut found = None;
    for line in stdout.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(flag), Some(refs), Some(summary)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let mut chars = flag.chars();
        let (Some(flag), None) = (chars.next(), chars.next()) else {
            continue;
        };
        let to = refs.rsplit_once(':').map_or(refs, |(_, to)| to);
        ensure!(
            to == want,
            "git reported {flag:?} for {to:?}, and this push was for {want} only"
        );
        ensure!(found.is_none(), "git reported {want} twice");
        found = Some((flag, summary.to_string()));
    }
    found.with_context(|| format!("git printed no status line for {want}"))
}

/// Push `pay` under its sign, the steps of cake-box-push/v1 in order:
/// 1. an approval id is required (the plan refuses `--apply` without one), and every program and
///    directory in `env` is an absolute path;
/// 2. the void list, read now (`not_void`);
/// 3. a read-only `chitin intent verify ID --subject git:C --json`: ok, the same id, the signer
///    `env.signer`, the stored text's sha256 the verdict's, a block equal to box, ref, E, C and ID
///    that has not expired by the clock read now, and `authorizes` not true;
/// 4. C is a commit in the local repository by object id only ([`local_commit_only`]), and the
///    private repository the push runs in is made and reads C by object id;
/// 5. one `git ls-remote`: the box holds E (nothing when E is zeroes), and never already C. This
///    only refuses early, so the sign is not spent on a push that cannot go;
/// 6. the clock, read again, is before `expires`; then the spend, `--consume cake-box-push`:
///    exit 0, ok, authorizes, `consumed.executor` cake-box-push, and the id, signer and text
///    digest of step 3;
/// 7. the clock, read again, is before `expires`; then the void list, read again, last;
/// 8. one `git push --porcelain` with E as the lease (create-only for zeroes) and `C^{commit}`
///    as the source. The claim is the push's own status line for the ref ([`porcelain_status`]):
///    `*` (created), ` ` (fast-forward) or `+` (forced) say this push moved it, and only those.
///    `=` (already up to date) says another writer put C there first: reported as not moved by
///    cake. `!` (rejected, such as a stale lease), any other flag, no line or a line for another
///    ref is a failure. The box's ref update is atomic against E, so a moved line means the box
///    went from exactly E to C.
///
/// A refusal in 1–5, or at the first clock check of 6, leaves the sign unspent; any failure from
/// the spend on leaves it spent.
///
/// What remains open (E4): a withdrawal or void written after the last void-list read in step 7
/// does not stop the push. That window is the time from that read to the box's ref update: one
/// process start and one ssh round trip. chitin's own refusal of a withdrawn sign is checked at
/// the spend, before it.
pub fn apply_pay_push(
    plan: &Plan,
    env: &PayEnv,
    not_void: &dyn Fn(&str) -> Result<()>,
) -> Result<String> {
    let pay = plan.pay().context("not a pay push")?;
    ensure!(plan.apply, "a dry run pushes nothing");
    let id = pay
        .approval
        .as_deref()
        .filter(|a| is_approval_id(a))
        .context("--apply needs --approval <12 lowercase hex>; nothing was sent and no sign was read")?;
    let (expect, commit) = (pay.expect.as_str(), pay.commit.as_str());
    let unspent = |why: String| {
        anyhow::anyhow!("approval {id}: {why}. Nothing was pushed, and the sign was not spent")
    };
    let spent = |why: String| {
        anyhow::anyhow!(
            "approval {id}: sign spent, nothing landed, needs a fresh sign: {why}. The sign is spent: this push needs a new sign"
        )
    };

    // 1
    let run = Run::new(env).map_err(|e| unspent(format!("{e:#}")))?;

    // 2
    not_void(id).map_err(|e| unspent(format!("{e:#}")))?;

    // 3
    let v = chitin_verdict(&run, id, commit, false).map_err(|e| unspent(format!("{e:#}")))?;
    if !v.exit_ok || !v.ok {
        return Err(unspent(format!("chitin refused it: {}", v.reason)));
    }
    if v.id.as_deref() != Some(id) {
        return Err(unspent(format!("chitin verified {:?}, not {id}", v.id)));
    }
    if v.signer.as_deref() != Some(env.signer) {
        return Err(unspent(format!(
            "the signer is {}, and only {} moves {PAY_PR_BRANCH}",
            v.signer.as_deref().unwrap_or("missing"),
            env.signer
        )));
    }
    let text = approved_text(env.chitin_state, id).map_err(|e| unspent(format!("{e:#}")))?;
    let text_sha256 = crate::pins::sha256(&text);
    if v.text_sha256.as_deref() != Some(text_sha256.as_str()) {
        return Err(unspent("the stored text is not the text chitin verified".into()));
    }
    let block = parse_block(&text)
        .map_err(|e| unspent(format!("the signed text has no valid {BLOCK_HEAD} block ({e:#})")))?;
    if block.approval != id || block.expect != expect || block.commit != commit {
        return Err(unspent(format!(
            "the block binds approval {} from {} to {}, not approval {id} from {expect} to {commit}",
            block.approval, block.expect, block.commit
        )));
    }
    chitin_agrees(&v, &text, "verify").map_err(|e| unspent(format!("{e:#}")))?;
    let expired = |at: &str| {
        let now = (env.clock)();
        (block.expires <= now).then(|| {
            format!(
                "the sign has expired: it ran to {} and the clock read {now} {at} (unix seconds)",
                block.expires
            )
        })
    };
    if let Some(why) = expired("at the verify") {
        return Err(unspent(why));
    }
    if v.authorizes == Some(true) {
        return Err(unspent(
            "chitin's read-only verify says it authorizes; only a spend does".into(),
        ));
    }

    // 4
    local_commit_only(&run, commit).map_err(|e| unspent(format!("{e:#}")))?;
    let peeled = format!("{commit}^{{commit}}");
    run.make_private()
        .and_then(|()| run.in_private(&["rev-parse", "--verify", "--end-of-options", &peeled]))
        .and_then(|got| {
            ensure!(
                got.trim_end_matches('\n') == commit,
                "the private repository reads {peeled} as {}, not {commit}",
                got.trim()
            );
            Ok(())
        })
        .map_err(|e| unspent(format!("the push's private repository: {e:#}")))?;

    // 5
    let before = box_holds(&run).map_err(|e| unspent(format!("{e:#}")))?;
    let want_before = (expect != NEW_REF_LEASE).then_some(expect);
    if before.as_deref() == Some(commit) {
        return Err(unspent(format!(
            "the box already holds {commit} at {PAY_PR_BRANCH}; a push there would move nothing"
        )));
    }
    if before.as_deref() != want_before {
        return Err(unspent(format!(
            "the box holds {} at {PAY_PR_BRANCH}, not {}",
            before.as_deref().unwrap_or("nothing"),
            want_before.unwrap_or("nothing")
        )));
    }

    // 6
    if let Some(why) = expired("just before the spend") {
        return Err(unspent(why));
    }
    let c = chitin_verdict(&run, id, commit, true).map_err(|e| {
        spent(format!("chitin's answer to the spend cannot be trusted ({e:#})"))
    })?;
    if !c.exit_ok || !c.ok {
        return Err(anyhow::anyhow!(
            "approval {id}: chitin did not spend it: {}. Nothing was pushed; a sign already spent needs a new sign",
            c.reason
        ));
    }
    if c.authorizes != Some(true) {
        return Err(spent(format!(
            "chitin's spend does not say it authorizes (authorizes is {})",
            c.authorizes.map_or("missing".into(), |a| a.to_string())
        )));
    }
    if c.executor.as_deref() != Some(CONSUMER) {
        return Err(spent(format!(
            "chitin's spend names the executor {}, not {CONSUMER}",
            c.executor.as_deref().unwrap_or("missing")
        )));
    }
    if c.outcome.as_deref().is_some_and(|o| o != "consumed-by-you") {
        return Err(spent(format!(
            "chitin's spend outcome is {:?}, not consumed-by-you",
            c.outcome
        )));
    }
    if c.id.as_deref() != Some(id) || c.signer != v.signer || c.text_sha256 != v.text_sha256 {
        return Err(spent(
            "chitin spent a sign whose id, signer or text differs from the one verified".into(),
        ));
    }
    chitin_agrees(&c, &text, "spend").map_err(|e| spent(format!("{e:#}")))?;

    // 8 (built before the last checks, so nothing but the process start follows them)
    let argv = pay_argv(env.remote, expect, commit).map_err(|e| spent(format!("{e:#}")))?;
    let mut push = run.git_bare();
    push.arg("--git-dir").arg(&run.private).args(&argv[1..]);

    // 7
    if let Some(why) = expired("just before the push") {
        return Err(spent(why));
    }
    not_void(id).map_err(|e| spent(format!("{e:#}")))?;

    // 8
    let out = push
        .output()
        .map_err(|e| spent(format!("git could not be run ({e})")))?;
    let want = format!("refs/heads/{PAY_PR_BRANCH}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let said = |why: String| {
        spent(format!(
            "{why}; git finished with {}: {}. Cake does not claim this push moved {PAY_PR_BRANCH}",
            out.status,
            stderr.trim()
        ))
    };
    let (flag, summary) = porcelain_status(&String::from_utf8_lossy(&out.stdout), &want)
        .map_err(|e| said(format!("{e:#}")))?;
    let create = expect == NEW_REF_LEASE;
    match flag {
        '*' if create && out.status.success() => {}
        ' ' | '+' if !create && out.status.success() => {}
        '=' => {
            return Err(said(format!(
                "not moved by cake: the box already held {commit} at {PAY_PR_BRANCH} when this push reached it ({summary}). Another writer put it there after the check; this push changed nothing"
            )));
        }
        '!' => {
            return Err(said(format!(
                "the box rejected the push ({summary}): {PAY_PR_BRANCH} no longer held {} when the push reached it, so another writer moved it after the check, and this push moved nothing",
                if create { "nothing" } else { expect }
            )));
        }
        _ => {
            return Err(said(format!(
                "git reported {flag:?} ({summary}) for {want}, which is not a move from {} by this push",
                if create { "nothing" } else { expect }
            )));
        }
    }
    Ok(format!(
        "{PAY_PR_BRANCH} on {} moved by this push from {} to {commit} (git: {flag:?} {summary}) under approval {id}, spent as {CONSUMER}",
        env.remote,
        if create { "nothing" } else { expect }
    ))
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

    const PAY_COMMIT: &str = "1234567890abcdef1234567890abcdef12345678";
    const PAY_REWORK: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";

    fn pay(dest: Option<&str>, branch: &str, expect: &str, commit: &str) -> Result<Plan> {
        let mut args: Vec<&str> = Vec::new();
        if let Some(b) = dest {
            args.extend(["--box", b]);
        }
        args.extend([trunk::PUSH_VERB, branch, "--expect", expect, "--commit", commit]);
        plan(&args)
    }

    /// The first push creates the branch (expect forty zeroes); the next moves it from exactly
    /// the commit it holds to the next one, fast-forward or not (the fold is rebased). Each is
    /// the exact commit, to the one branch on the cake-box, with the expected commit as the lease.
    #[test]
    fn the_pay_branch_moves_from_the_expected_commit_to_the_named_one_on_the_cake_box_only() -> Result<()> {
        for (expect, commit) in [(NEW_REF_LEASE, PAY_COMMIT), (PAY_COMMIT, PAY_REWORK), (PAY_REWORK, PAY_COMMIT)] {
            let push = pay(None, "pr/pay-sandbox-fold6", expect, commit)?;
            assert!(push.is_dry_run());
            let argv = push.argv();
            assert_eq!(
                argv[argv.len() - 1],
                format!("{commit}^{{commit}}:refs/heads/pr/pay-sandbox-fold6")
            );
            assert_eq!(
                argv[argv.len() - 2],
                "ssh://work-goal1-claxbot-pay@planar-jump/home/bobby/clax.git"
            );
            // forty zeroes is create-only: git's empty expect
            let lease = if expect == NEW_REF_LEASE { "" } else { expect };
            assert!(
                argv.contains(&format!("--force-with-lease=refs/heads/pr/pay-sandbox-fold6:{lease}")),
                "{argv:?}"
            );
            assert_eq!(argv.iter().filter(|a| a.starts_with("--force-with-lease")).count(), 1, "{argv:?}");
            // the push's own status line is read: --porcelain, never -q
            assert!(argv.iter().any(|a| a == "--porcelain") && !argv.iter().any(|a| a == "-q"), "{argv:?}");
            for kv in ["core.hooksPath=/dev/null", "credential.helper=", "protocol.allow=never", "protocol.ssh.allow=always", "push.gpgSign=false"] {
                assert!(argv.windows(2).any(|w| w[0] == "-c" && w[1] == kv), "{kv}: {argv:?}");
            }
            assert!(!argv.iter().any(|a| a == "protocol.file.allow=always"), "{argv:?}");
            assert!(!argv.iter().any(|a| a.contains("HEAD") || a == "--force" || a == "-f" || a.starts_with('+') || a.starts_with("--delete") || a == "-d"), "{argv:?}");
            let apply = plan(&[
                trunk::PUSH_VERB,
                "pr/pay-sandbox-fold6",
                "--expect",
                expect,
                "--commit",
                commit,
                "--approval",
                "0123456789ab",
                "--apply",
            ])?;
            assert!(!apply.is_dry_run());
            assert_eq!(apply.argv(), argv);
            // an applied pay plan never goes through the plain transport
            assert!(apply.execute(|_| panic!("the pay push is not a plain transport")).is_err());
        }
        Ok(())
    }

    /// Every other pr/ name, every prefix, suffix, case and path trick, with or without --commit.
    #[test]
    fn no_other_pr_branch_is_pushed() {
        for branch in [
            "pr/pay-sandbox-fold5",
            "pr/pay-sandbox-fold7",
            "pr/pay-sandbox-fold",
            "pr/pay-sandbox-fold66",
            "pr/pay-sandbox-fold6-x",
            "pr/pay-sandbox-fold6/x",
            "pr/x-pay-sandbox-fold6",
            "pr/pay-sandbox-proof",
            "pr/main",
            "pr/",
            "pr/../main",
            "pr/pay-sandbox-fold6/../main",
            "pr/a:b",
            "pr/-n",
            "PR/pay-sandbox-fold6",
            "Pr/pay-sandbox-fold6",
            "pr/PAY-SANDBOX-FOLD6",
            "prx/pay-sandbox-fold6",
            "xpr/pay-sandbox-fold6",
            "pr//pay-sandbox-fold6",
            " pr/pay-sandbox-fold6",
            "pr/pay-sandbox-fold6 ",
            "refs/heads/pr/pay-sandbox-fold6",
            "refs/heads/pr/pay-sandbox-fold5",
            "refs/tags/pr/pay-sandbox-fold6",
            "scratch/pay-sandbox-fold6",
            "absorb-wip",
            "main",
        ] {
            for expect in [NEW_REF_LEASE, PAY_REWORK] {
                assert!(pay(None, branch, expect, PAY_COMMIT).is_err(), "--expect {expect} {branch:?}");
            }
            if branch.trim_start_matches("refs/heads/").starts_with("pr/") {
                for lease in [NEW_REF_LEASE, LEASE] {
                    assert!(
                        plan(&[trunk::PUSH_VERB, branch, "--lease", lease]).is_err(),
                        "{branch:?} with --lease"
                    );
                }
            }
        }
        // the pay branch itself never goes as HEAD, nor through --lease
        for lease in [NEW_REF_LEASE, LEASE] {
            assert!(plan(&[trunk::PUSH_VERB, "pr/pay-sandbox-fold6", "--lease", lease]).is_err());
        }
    }

    /// Another box: a pool member, the golden box, a look-alike.
    #[test]
    fn the_pay_branch_goes_to_no_other_box() {
        for b in ["seats-vqw7", "seats-a1b2", "seats-golden", "work-goal1-claxbot-pay2", "other"] {
            assert!(pay(Some(b), "pr/pay-sandbox-fold6", NEW_REF_LEASE, PAY_COMMIT).is_err(), "{b}");
        }
        assert!(pay(Some("work-goal1-claxbot-pay"), "pr/pay-sandbox-fold6", NEW_REF_LEASE, PAY_COMMIT).is_ok());
    }

    /// The expected and new commits: full lowercase ids only, never a ref name, never omitted,
    /// never the same, never "delete" (forty zeroes as --commit), and the flags only in order.
    #[test]
    fn the_pay_push_takes_one_exact_expected_and_one_exact_new_commit() {
        let bad = [
            "HEAD",
            "main",
            "",
            "0",
            "1234567",
            "1234567890ABCDEF1234567890ABCDEF12345678",
            "1234567890abcdef1234567890abcdef1234567",
            "1234567890abcdef1234567890abcdef123456789",
            "1234567890abcdef1234567890abcdef1234567g",
            "-n",
            "+1234567890abcdef1234567890abcdef12345678",
            "1234567890abcdef1234567890abcdef12345678:refs/heads/main",
        ];
        for c in bad {
            assert!(pay(None, "pr/pay-sandbox-fold6", NEW_REF_LEASE, c).is_err(), "--commit {c:?}");
            assert!(pay(None, "pr/pay-sandbox-fold6", c, PAY_COMMIT).is_err(), "--expect {c:?}");
        }
        // a deletion: the new commit forty zeroes
        assert!(pay(None, "pr/pay-sandbox-fold6", PAY_COMMIT, NEW_REF_LEASE).is_err());
        // nothing to move
        assert!(pay(None, "pr/pay-sandbox-fold6", PAY_COMMIT, PAY_COMMIT).is_err());
        // --expect omitted, --commit omitted, out of order, twice, or --lease in its place
        let p = "pr/pay-sandbox-fold6";
        for args in [
            vec![trunk::PUSH_VERB, p, "--commit", PAY_COMMIT],
            vec![trunk::PUSH_VERB, p, "--commit", PAY_COMMIT, "--apply"],
            vec![trunk::PUSH_VERB, p, "--expect", NEW_REF_LEASE],
            vec![trunk::PUSH_VERB, p, "--expect", NEW_REF_LEASE, "--apply"],
            vec![trunk::PUSH_VERB, p, "--commit", PAY_COMMIT, "--expect", NEW_REF_LEASE],
            vec![trunk::PUSH_VERB, p, "--lease", NEW_REF_LEASE, "--commit", PAY_COMMIT],
            vec![trunk::PUSH_VERB, p, "--expect", NEW_REF_LEASE, "--commit", PAY_COMMIT, "--commit", PAY_REWORK],
            vec![trunk::PUSH_VERB, p, "--expect", NEW_REF_LEASE, "--expect", PAY_REWORK, "--commit", PAY_COMMIT],
            vec![trunk::PUSH_VERB, p, "--expect", NEW_REF_LEASE, "--commit", PAY_COMMIT, "--force"],
            vec![trunk::PUSH_VERB, "--delete", p],
        ] {
            assert!(plan(&args).is_err(), "{args:?}");
        }
        // --expect/--commit are not taken by the other branches
        assert!(pay(None, "scratch/a", LEASE, PAY_COMMIT).is_err());
        assert!(pay(None, "absorb-wip", LEASE, PAY_COMMIT).is_err());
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

    // apply_pay_push, against real bare repositories and a stand-in chitin

    use serde_json::{Value, json};

    const ID: &str = "0123456789ab";
    const FAR: &str = "2099-01-01T00:00:00Z";
    /// 2027-01-15T08:00:00Z
    const NOW: u64 = 1_800_000_000;
    const UNSPENT: &str = "the sign was not spent";
    const SPENT: &str = "sign spent, nothing landed, needs a fresh sign";
    /// a clock reading after FAR
    const LATE: u64 = 5_000_000_000;

    /// chitin intent verify, as chitin#273 answers it (bash 3.2): verify.json for a read-only
    /// verify; for `--consume`, consume.json once, then "already consumed" with exit 1. Every call
    /// is logged to `calls` and its environment to `chitin-env`; with `void-on-consume` present,
    /// the spend also voids the id, and an executable `on-consume` runs at the spend (a second
    /// writer on the box, or new local refs, between the checks and the push).
    const STAND_IN_CHITIN: &str = r#"#!/bin/bash
d=$(cd "$(dirname "$0")" && pwd)
id="$3"
echo "$*" >> "$d/calls"
env > "$d/chitin-env"
case " $* " in
  *" --consume "*)
    if [ -f "$d/consumed-$id" ]; then
      echo "{\"ok\":false,\"id\":\"$id\",\"reason\":\"already consumed by cake-box-push under id $id\"}"
      exit 1
    fi
    : > "$d/consumed-$id"
    if [ -f "$d/void-on-consume" ]; then echo "$id" >> "$d/void"; fi
    if [ -x "$d/on-consume" ]; then "$d/on-consume" || exit 3; fi
    cat "$d/consume.json"
    exit 0
    ;;
esac
cat "$d/verify.json"
if [ -f "$d/verify.rc" ]; then exit "$(cat "$d/verify.rc")"; fi
exit 0
"#;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// The first `name` on the test's own PATH (the rig's setup, never apply_pay_push, looks
    /// programs up).
    fn which(name: &str) -> PathBuf {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|d| d.join(name))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("no {name} on the test's PATH"))
    }

    fn executable(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// ssh for an `ssh://` rig: logs its arguments to `ssh-calls` and its environment to
    /// `ssh-env`, then serves the box's bare repository itself, as sshd would.
    const STAND_IN_SSH: &str = r#"#!/bin/bash
echo "$*" >> '@ROOT@/ssh-calls'
env > '@ROOT@/ssh-env'
case "$*" in
  *git-receive-pack*) exec '@GIT@' receive-pack '@BARE@' ;;
  *git-upload-pack*) exec '@GIT@' upload-pack '@BARE@' ;;
esac
exit 2
"#;

    /// Every hostile program: it records that it ran, and fails.
    const HOSTILE_PROGRAM: &str = "#!/bin/bash\necho \"$0 $*\" >> '@ROOT@/hostile-ran'\nexit 1\n";
    const HOSTILE_PROGRAMS: &[&str] = &["git", "ssh", "chitin", "git-receive-pack", "git-upload-pack", "sh", "marker"];

    struct Rig {
        _dir: Option<tempfile::TempDir>,
        root: PathBuf,
        work: PathBuf,
        bare: PathBuf,
        chitin: PathBuf,
        /// the real git, by absolute path
        git_bin: PathBuf,
        /// the box as apply_pay_push is given it: the bare repository's path, or an ssh:// URL
        /// served by the stand-in ssh
        remote: String,
        a: String,
        b: String,
        /// a third commit, signed for by nothing
        x: String,
    }

    impl Rig {
        fn new() -> Rig {
            Rig::make(false)
        }

        fn new_ssh() -> Rig {
            Rig::make(true)
        }

        fn make(ssh: bool) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let root = root.as_path();
            let git_bin = which("git").canonicalize().unwrap();
            git(root, &["init", "-q", "--bare", "decoy.git"]);
            for d in ["home", "scratch", "hostile/home", "hostile/xdg/git", "hostile/tmp", "hostile/hooks", "hostile/template/hooks", "hostile/state/approved"] {
                fs::create_dir_all(root.join(d)).unwrap();
            }
            fs::write(root.join("ssh_config"), "").unwrap();
            fs::write(root.join("known_hosts"), "").unwrap();
            let fill = |s: &str| {
                s.replace("@GIT@", git_bin.to_str().unwrap())
                    .replace("@BARE@", root.join("box.git").to_str().unwrap())
                    .replace("@ROOT@", root.to_str().unwrap())
            };
            executable(&root.join("bin/ssh"), &fill(STAND_IN_SSH));
            for name in HOSTILE_PROGRAMS {
                executable(&root.join("hostile/bin").join(name), &fill(HOSTILE_PROGRAM));
            }
            for hook in ["pre-push", "post-update", "reference-transaction"] {
                executable(&root.join("hostile/hooks").join(hook), &fill(HOSTILE_PROGRAM));
                executable(&root.join("hostile/template/hooks").join(hook), &fill(HOSTILE_PROGRAM));
            }
            git(root, &["init", "-q", "work"]);
            git(root, &["init", "-q", "--bare", "box.git"]);
            let work = root.join("work");
            let mut ids = Vec::new();
            for m in ["a", "b", "x"] {
                git(&work, &["commit", "-q", "--allow-empty", "-m", m]);
                ids.push(git(&work, &["rev-parse", "HEAD"]));
            }
            // the box holds the three commits' objects (as a box that was pushed to before does),
            // under no branch, so `box_at` can point the pay branch at any of them
            let bare = root.join("box.git");
            git(&bare, &["fetch", "-q", work.to_str().unwrap(), "HEAD:refs/seed/all"]);
            git(&bare, &["update-ref", "-d", "refs/seed/all"]);
            let cd = root.join("chitin");
            fs::create_dir_all(cd.join("state/approved")).unwrap();
            let chitin = cd.join("chitin");
            executable(&chitin, STAND_IN_CHITIN);
            fs::write(cd.join("void"), "").unwrap();
            let [a, b, x] = <[String; 3]>::try_from(ids).unwrap();
            let remote = if ssh {
                format!("ssh://box@cake-test{}", bare.display())
            } else {
                bare.display().to_string()
            };
            // what a child process needs to open this rig without running git (`Rig::open`)
            fs::write(
                root.join("rig.txt"),
                format!("{}\n{remote}\n{a}\n{b}\n{x}\n", git_bin.display()),
            )
            .unwrap();
            let mut rig = Rig::open(root.to_path_buf());
            rig._dir = Some(dir);
            rig
        }

        /// The rig at `root`, from rig.txt: runs nothing, so a child under a hostile environment
        /// can use it.
        fn open(root: PathBuf) -> Rig {
            let text = fs::read_to_string(root.join("rig.txt")).unwrap();
            let l: Vec<&str> = text.lines().collect();
            Rig {
                _dir: None,
                work: root.join("work"),
                bare: root.join("box.git"),
                chitin: root.join("chitin/chitin"),
                git_bin: PathBuf::from(l[0]),
                remote: l[1].to_string(),
                a: l[2].to_string(),
                b: l[3].to_string(),
                x: l[4].to_string(),
                root,
            }
        }

        fn hostile(&self, rel: &str) -> String {
            self.root.join("hostile").join(rel).display().to_string()
        }

        fn decoy(&self) -> String {
            self.root.join("decoy.git").display().to_string()
        }

        /// Runs `body` (bash) at the spend, inside chitin's spend: after every check before it.
        fn on_consume(&self, body: &str) {
            executable(&self.cd().join("on-consume"), &format!("#!/bin/bash\nset -e\n{body}\n"));
        }

        /// Another writer moving the box's pay branch to `sha` at the spend.
        fn second_writer_at_the_spend(&self, sha: &str) {
            self.on_consume(&format!(
                "'{}' --git-dir '{}' update-ref refs/heads/{PAY_PR_BRANCH} {sha}",
                self.git_bin.display(),
                self.bare.display()
            ));
        }

        fn cd(&self) -> PathBuf {
            self.chitin.parent().unwrap().to_path_buf()
        }

        fn box_at(&self, sha: &str) {
            git(&self.bare, &["update-ref", &format!("refs/heads/{PAY_PR_BRANCH}"), sha]);
        }

        fn box_head(&self) -> Option<String> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.bare)
                .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{PAY_PR_BRANCH}")])
                .output()
                .unwrap();
            out.status.success().then(|| String::from_utf8(out.stdout).unwrap().trim().to_string())
        }

        fn spent(&self) -> bool {
            self.cd().join(format!("consumed-{ID}")).exists()
        }

        fn calls(&self) -> String {
            fs::read_to_string(self.cd().join("calls")).unwrap_or_default()
        }

        /// The sign: its stored text and chitin's two answers.
        fn sign(&self, text: &str, verify: Value, consume: Value) {
            let cd = self.cd();
            let record = json!({"id": ID, "frame": {"text": text}});
            fs::write(cd.join(format!("state/approved/{ID}.json")), record.to_string()).unwrap();
            fs::write(cd.join("verify.json"), verify.to_string()).unwrap();
            fs::write(cd.join("consume.json"), consume.to_string()).unwrap();
        }

        /// A good sign for `expect` → `commit`, with chitin's good answers.
        fn sign_good(&self, expect: &str, commit: &str) -> String {
            let text = block_text(ID, expect, commit, FAR);
            self.sign(&text, verdict(&text), spend(&text));
            text
        }

        fn run(&self, expect: &str, commit: &str) -> Result<String> {
            let p = plan(&[
                trunk::PUSH_VERB,
                PAY_PR_BRANCH,
                "--expect",
                expect,
                "--commit",
                commit,
                "--approval",
                ID,
                "--apply",
            ])?;
            self.run_plan(&p)
        }

        fn run_plan(&self, p: &Plan) -> Result<String> {
            self.run_plan_at(p, &[NOW])
        }

        /// The push with the clock reading `times` in turn (the last one again after that).
        fn run_at(&self, expect: &str, commit: &str, times: &[u64]) -> Result<String> {
            let p = plan(&[
                trunk::PUSH_VERB, PAY_PR_BRANCH, "--expect", expect, "--commit", commit, "--approval", ID, "--apply",
            ])?;
            self.run_plan_at(&p, times)
        }

        fn run_plan_at(&self, p: &Plan, times: &[u64]) -> Result<String> {
            let state = self.cd().join("state");
            let ssh = self.root.join("bin/ssh");
            let ssh_config = self.root.join("ssh_config");
            let known_hosts = self.root.join("known_hosts");
            let home = self.root.join("home");
            let scratch = self.root.join("scratch");
            let tools = PayTools {
                git: &self.git_bin,
                ssh: &ssh,
                chitin: &self.chitin,
                ssh_config: &ssh_config,
                known_hosts: &known_hosts,
            };
            let read = std::cell::Cell::new(0usize);
            let clock = || {
                let n = read.get();
                read.set(n + 1);
                times[n.min(times.len() - 1)]
            };
            let env = PayEnv {
                repo: &self.work,
                remote: &self.remote,
                tools: &tools,
                home: &home,
                chitin_state: &state,
                scratch: &scratch,
                signer: "bobby",
                clock: &clock,
            };
            let void = self.cd().join("void");
            apply_pay_push(p, &env, &|id| {
                let t = fs::read_to_string(&void)?;
                ensure!(!t.lines().any(|l| l.trim() == id), "approval {id} is void");
                Ok(())
            })
        }
    }

    fn block_text(id: &str, expect: &str, commit: &str, expires: &str) -> String {
        format!(
            "Push the pay fold to the cake-box.\n\ncake-box-push/v1\napproval: {id}\noperation: box-push\nbox: {BOX}\nref: refs/heads/{PAY_PR_BRANCH}\nexpect: {expect}\ncommit: {commit}\nexpires: {expires}\nend cake-box-push/v1"
        )
    }

    /// chitin#273's top-level `block` for `text`: the kind, and each `key: value` line of the
    /// seven block keys, as chitin's own parser reads them (src/signed-block.ts).
    fn block_of(text: &str) -> Value {
        let mut b = serde_json::Map::new();
        b.insert("kind".into(), json!("box-push"));
        for l in text.lines() {
            if let Some((k, v)) = l.split_once(": ") {
                if ["approval", "operation", "box", "ref", "expect", "commit", "expires"].contains(&k) {
                    b.insert(k.into(), json!(v));
                }
            }
        }
        Value::Object(b)
    }

    fn verdict(text: &str) -> Value {
        json!({
            "ok": true, "id": ID, "signer": "bobby", "text_sha256": crate::pins::sha256(text),
            "ledger": "instances/v1", "block": block_of(text)
        })
    }

    fn spend(text: &str) -> Value {
        json!({
            "ok": true, "id": ID, "signer": "bobby", "text_sha256": crate::pins::sha256(text),
            "authorizes": true, "consumed": {"executor": "cake-box-push"}, "ledger": "instances/v1",
            "block": block_of(text)
        })
    }

    fn refused(r: Result<String>, has: &[&str]) -> String {
        let e = format!("{:#}", r.expect_err("must refuse"));
        for h in has {
            assert!(e.contains(h), "{e:?} lacks {h:?}");
        }
        e
    }

    /// Refused before the spend: nothing moved and the sign is unspent.
    fn refused_unspent(rig: &Rig, r: Result<String>, has: &str, box_was: Option<&str>) {
        refused(r, &[has, UNSPENT]);
        assert!(!rig.spent(), "the sign must not be spent");
        assert_eq!(rig.box_head().as_deref(), box_was);
    }

    #[test]
    fn the_happy_path_moves_the_ref_exactly_from_expect_to_commit() -> Result<()> {
        let rig = Rig::new();
        rig.sign_good(NEW_REF_LEASE, &rig.a);
        rig.run(NEW_REF_LEASE, &rig.a)?;
        assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()));
        assert!(rig.spent());

        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        let said = rig.run(&rig.a, &rig.b)?;
        assert!(said.contains(&rig.b), "{said}");
        let listed = git(&rig.work, &["ls-remote", rig.bare.to_str().unwrap()]);
        assert_eq!(listed, format!("{}\trefs/heads/{PAY_PR_BRANCH}", rig.b));
        // chitin was asked about C only, never E; one verify, one spend
        let calls = rig.calls();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert!(calls.contains(&format!("--subject git:{}", rig.b)));
        assert!(!calls.contains(&rig.a), "{calls}");
        assert!(calls.lines().nth(1).unwrap().contains("--consume cake-box-push --json"));
        Ok(())
    }

    #[test]
    fn apply_without_approval_refuses_and_a_dry_run_needs_none() -> Result<()> {
        let rig = Rig::new();
        let e = plan(&[trunk::PUSH_VERB, PAY_PR_BRANCH, "--expect", NEW_REF_LEASE, "--commit", &rig.a, "--apply"])
            .unwrap_err();
        assert!(format!("{e:#}").contains("--apply needs --approval"), "{e:#}");
        for bad in ["0123456789AB", "0123456789a", "0123456789abc", "-n", ""] {
            assert!(plan(&[trunk::PUSH_VERB, PAY_PR_BRANCH, "--expect", NEW_REF_LEASE, "--commit", &rig.a, "--approval", bad, "--apply"]).is_err(), "{bad:?}");
        }
        // a dry run, with or without an approval, prints the plan and pushes nothing
        for args in [vec![], vec!["--approval", ID]] {
            let mut w = vec![trunk::PUSH_VERB, PAY_PR_BRANCH, "--expect", NEW_REF_LEASE, "--commit", &rig.a];
            w.extend(args);
            let p = plan(&w)?;
            assert!(p.is_dry_run());
            assert!(rig.run_plan(&p).is_err());
        }
        assert!(rig.calls().is_empty());
        assert_eq!(rig.box_head(), None);
        Ok(())
    }

    #[test]
    fn a_second_use_refuses_at_the_spend_and_nothing_moves() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        // another run spent this sign already
        let out = Command::new(&rig.chitin)
            .args(["intent", "verify", ID, "--subject", &format!("git:{}", rig.b), "--consume", "cake-box-push", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let e = refused(rig.run(&rig.a, &rig.b), &["chitin did not spend it", "already consumed", "Nothing was pushed"]);
        assert!(!e.contains(UNSPENT), "{e}");
        assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()));
    }

    #[test]
    fn a_to_b_to_a_replay_refuses_at_the_spend_and_the_box_stays_at_a() -> Result<()> {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        rig.run(&rig.a, &rig.b)?;
        assert_eq!(rig.box_head().as_deref(), Some(rig.b.as_str()));
        // the box goes back to A by hand: the lease would match again
        rig.box_at(&rig.a);
        refused(rig.run(&rig.a, &rig.b), &["chitin did not spend it", "already consumed"]);
        assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()));
        Ok(())
    }

    #[test]
    fn a_different_sha_pair_than_the_block_refuses() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        // another expect (the box really holds X), another commit
        rig.box_at(&rig.x);
        refused_unspent(&rig, rig.run(&rig.x, &rig.b), "the block binds", Some(&rig.x));
        rig.box_at(&rig.a);
        refused_unspent(&rig, rig.run(&rig.a, &rig.x), "the block binds", Some(&rig.a));
    }

    #[test]
    fn a_void_listed_id_refuses_before_the_verify() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        fs::write(rig.cd().join("void"), format!("{ID}\n")).unwrap();
        refused_unspent(&rig, rig.run(&rig.a, &rig.b), "is void", Some(&rig.a));
        assert!(rig.calls().is_empty(), "chitin was asked: {}", rig.calls());
    }

    #[test]
    fn an_id_voided_after_the_verify_refuses_before_the_push() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        fs::write(rig.cd().join("void-on-consume"), "").unwrap();
        refused(rig.run(&rig.a, &rig.b), &["is void", SPENT]);
        assert!(rig.spent());
        assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()));
    }

    #[test]
    fn chitin_saying_withdrawn_or_not_ok_refuses() {
        for (ok, rc) in [(false, "1"), (true, "1"), (false, "0")] {
            let rig = Rig::new();
            rig.box_at(&rig.a);
            let text = rig.sign_good(&rig.a, &rig.b);
            let mut v = verdict(&text);
            v["ok"] = json!(ok);
            v["reason"] = json!("withdrawn");
            rig.sign(&text, v, spend(&text));
            fs::write(rig.cd().join("verify.rc"), rc).unwrap();
            refused_unspent(&rig, rig.run(&rig.a, &rig.b), "chitin refused it", Some(&rig.a));
        }
    }

    /// One read-only verify answer, changed by `edit`, refuses before the spend.
    fn bad_verify(edit: impl Fn(&mut Value), has: &str) {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        let text = rig.sign_good(&rig.a, &rig.b);
        let mut v = verdict(&text);
        edit(&mut v);
        rig.sign(&text, v, spend(&text));
        refused_unspent(&rig, rig.run(&rig.a, &rig.b), has, Some(&rig.a));
    }

    #[test]
    fn a_signer_other_than_bobby_refuses() {
        bad_verify(|v| v["signer"] = json!("bg"), "the signer is bg");
        bad_verify(|v| v["signer"] = Value::Null, "the signer is missing");
    }

    #[test]
    fn a_verdict_for_another_id_refuses() {
        bad_verify(|v| v["id"] = json!("ba9876543210"), "chitin verified");
    }

    #[test]
    fn a_text_sha_mismatch_refuses() {
        bad_verify(|v| v["text_sha256"] = json!(crate::pins::sha256("another text")), "not the text chitin verified");
    }

    #[test]
    fn a_read_only_verify_that_says_it_authorizes_refuses() {
        bad_verify(|v| v["authorizes"] = json!(true), "only a spend does");
    }

    #[test]
    fn a_malformed_block_refuses() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        let good = block_text(ID, &rig.a, &rig.b, FAR);
        let swap = |from: &str, to: &str| good.replacen(from, to, 1);
        let cases = [
            ("extra line", swap("operation: box-push\n", "operation: box-push\nnote: x\n")),
            ("trailing newline", format!("{good}\n")),
            ("text after the end", format!("{good}\nmore")),
            ("CRLF", good.replace('\n', "\r\n")),
            ("wrong box", swap(BOX, "seats-vqw7")),
            ("wrong ref", swap("refs/heads/pr/pay-sandbox-fold6", "refs/heads/pr/pay-sandbox-fold5")),
            ("wrong operation", swap("operation: box-push", "operation: land")),
            ("approval mismatch", block_text("ba9876543210", &rig.a, &rig.b, FAR)),
            ("expired", block_text(ID, &rig.a, &rig.b, "2027-01-15T07:59:59Z")),
            ("expires now", block_text(ID, &rig.a, &rig.b, "2027-01-15T08:00:00Z")),
            ("bad expires", block_text(ID, &rig.a, &rig.b, "2099-02-30T00:00:00Z")),
            ("fields out of order", swap("box: work-goal1-claxbot-pay\nref: refs/heads/pr/pay-sandbox-fold6", "ref: refs/heads/pr/pay-sandbox-fold6\nbox: work-goal1-claxbot-pay")),
            ("two spaces", swap("approval: ", "approval:  ")),
            ("uppercase commit", block_text(ID, &rig.a, &rig.b.to_uppercase(), FAR)),
            ("cake-land mention", format!("see cake-land/v1\n{good}")),
            ("second block mention", format!("cake-box-push/v1 above\n{good}")),
            ("no block", "Push it.".to_string()),
        ];
        for (what, text) in cases {
            rig.sign(&text, verdict(&text), spend(&text));
            let e = refused(rig.run(&rig.a, &rig.b), &[UNSPENT]);
            assert!(
                e.contains("no valid cake-box-push/v1 block") || e.contains("the block binds") || e.contains("expired"),
                "{what}: {e}"
            );
            assert!(!rig.spent(), "{what}");
            assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()), "{what}");
        }
        // the good one still goes, from the same rig
        rig.sign(&good, verdict(&good), spend(&good));
        rig.run(&rig.a, &rig.b).unwrap();
    }

    /// One spend answer, changed by `edit`, refuses after the spend: nothing moves, the sign is spent.
    fn bad_spend(edit: impl Fn(&mut Value), has: &str) {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        let text = rig.sign_good(&rig.a, &rig.b);
        let mut c = spend(&text);
        edit(&mut c);
        rig.sign(&text, verdict(&text), c);
        refused(rig.run(&rig.a, &rig.b), &[has, SPENT]);
        assert!(rig.spent());
        assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()));
    }

    #[test]
    fn a_spend_whose_outcome_is_not_consumed_by_you_refuses() {
        bad_spend(|c| c["outcome"] = json!("verified"), "not consumed-by-you");
    }

    #[test]
    fn a_spend_that_does_not_authorize_refuses() {
        bad_spend(|c| c["authorizes"] = json!(false), "authorizes is false");
        bad_spend(|c| drop(c.as_object_mut().unwrap().remove("authorizes")), "authorizes is missing");
    }

    #[test]
    fn a_spend_missing_consumed_executor_refuses() {
        bad_spend(|c| drop(c.as_object_mut().unwrap().remove("consumed")), "executor missing");
        bad_spend(|c| c["consumed"] = json!({}), "executor missing");
    }

    #[test]
    fn a_spend_under_another_executor_refuses() {
        bad_spend(|c| c["consumed"]["executor"] = json!("cake-land"), "executor cake-land");
    }

    #[test]
    fn a_spend_of_another_id_signer_or_text_refuses() {
        bad_spend(|c| c["id"] = json!("ba9876543210"), "differs from the one verified");
        bad_spend(|c| c["signer"] = json!("bg"), "differs from the one verified");
        bad_spend(|c| c["text_sha256"] = json!(crate::pins::sha256("x")), "differs from the one verified");
    }

    #[test]
    fn a_local_ref_named_like_the_commit_refuses() {
        for how in ["branch", "tag", "git-dir file"] {
            let rig = Rig::new();
            rig.box_at(&rig.a);
            rig.sign_good(&rig.a, &rig.b);
            // the decoy points at X: pushing it would put X on the box
            match how {
                "branch" => drop(git(&rig.work, &["branch", &rig.b, &rig.x])),
                "tag" => drop(git(&rig.work, &["tag", &rig.b, &rig.x])),
                _ => {
                    let p = git(&rig.work, &["rev-parse", "--git-path", &rig.b]);
                    fs::write(rig.work.join(p), format!("{}\n", rig.x)).unwrap();
                }
            }
            refused_unspent(&rig, rig.run(&rig.a, &rig.b), "named like the commit", Some(&rig.a));
        }
    }

    #[test]
    fn a_commit_missing_locally_refuses() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        let absent = "1234567890abcdef1234567890abcdef12345678";
        rig.sign_good(&rig.a, absent);
        refused_unspent(&rig, rig.run(&rig.a, absent), "is not a commit in the local repository", Some(&rig.a));
    }

    #[test]
    fn a_box_that_already_holds_the_commit_refuses_before_the_spend() {
        let rig = Rig::new();
        rig.box_at(&rig.b);
        rig.sign_good(&rig.a, &rig.b);
        refused_unspent(&rig, rig.run(&rig.a, &rig.b), "already holds", Some(&rig.b));
    }

    #[test]
    fn a_box_holding_neither_expect_nor_commit_refuses_before_the_spend() {
        let rig = Rig::new();
        rig.box_at(&rig.x);
        rig.sign_good(&rig.a, &rig.b);
        refused_unspent(&rig, rig.run(&rig.a, &rig.b), "not ", Some(&rig.x));
        // a branch there when the sign says none yet
        let rig = Rig::new();
        rig.box_at(&rig.x);
        rig.sign_good(NEW_REF_LEASE, &rig.b);
        refused_unspent(&rig, rig.run(NEW_REF_LEASE, &rig.b), "not nothing", Some(&rig.x));
        // none there when the sign names one
        let rig = Rig::new();
        rig.sign_good(&rig.a, &rig.b);
        refused_unspent(&rig, rig.run(&rig.a, &rig.b), "holds nothing", None);
    }

    // chitin#273: one ledger, and chitin's parse of the block agrees with cake's

    /// chitin's block for the good sign of `rig.a` → `rig.b`, as cake reads it.
    fn chitin_block(rig: &Rig) -> Value {
        json!({
            "kind": "box-push", "approval": ID, "operation": "box-push", "box": BOX,
            "ref": format!("refs/heads/{PAY_PR_BRANCH}"), "expect": rig.a, "commit": rig.b, "expires": FAR
        })
    }

    #[test]
    fn a_verify_without_the_instances_ledger_refuses_unspent() {
        bad_verify(|v| drop(v.as_object_mut().unwrap().remove("ledger")), "names no ledger");
        bad_verify(|v| v["ledger"] = Value::Null, "names no ledger");
        bad_verify(|v| v["ledger"] = json!("intents/v0"), "names the ledger \"intents/v0\"");
        bad_verify(|v| v["ledger"] = json!("instances/v2"), "not \"instances/v1\"");
        bad_verify(|v| v["ledger"] = json!(1), "names no ledger");
    }

    #[test]
    fn a_spend_without_the_instances_ledger_refuses_spent() {
        bad_spend(|c| drop(c.as_object_mut().unwrap().remove("ledger")), "chitin's spend names no ledger");
        bad_spend(|c| c["ledger"] = json!("intents/v0"), "chitin's spend names the ledger");
        bad_spend(|c| c["ledger"] = json!(""), "chitin's spend names the ledger");
    }

    #[test]
    fn a_verify_without_a_block_refuses_unspent() {
        bad_verify(|v| drop(v.as_object_mut().unwrap().remove("block")), "chitin's verify carries no block");
        bad_verify(|v| v["block"] = Value::Null, "chitin's verify carries no block");
    }

    #[test]
    fn a_spend_without_a_block_refuses_spent() {
        bad_spend(|c| drop(c.as_object_mut().unwrap().remove("block")), "chitin's spend carries no block");
        bad_spend(|c| c["block"] = Value::Null, "chitin's spend carries no block");
    }

    #[test]
    fn chitin_block_equal_to_cakes_parse_goes() -> Result<()> {
        for expires in [json!(FAR), json!(utc_seconds(FAR).unwrap())] {
            let rig = Rig::new();
            rig.box_at(&rig.a);
            let text = rig.sign_good(&rig.a, &rig.b);
            let mut block = chitin_block(&rig);
            block["expires"] = expires.clone();
            let (mut v, mut c) = (verdict(&text), spend(&text));
            v["block"] = block.clone();
            c["block"] = block;
            rig.sign(&text, v, c);
            let said = rig.run(&rig.a, &rig.b)?;
            assert!(said.contains("moved by this push"), "{expires}: {said}");
            assert_eq!(rig.box_head().as_deref(), Some(rig.b.as_str()));
        }
        Ok(())
    }

    /// Each way chitin's block can differ from cake's parse.
    fn block_edits() -> [(&'static str, fn(&mut Value)); 13] {
        [
            ("another commit", |b| b["commit"] = json!("ffffffffffffffffffffffffffffffffffffffff")),
            ("another expect", |b| b["expect"] = json!("0000000000000000000000000000000000000000")),
            ("another ref", |b| b["ref"] = json!("refs/heads/pr/pay-sandbox-fold5")),
            ("another box", |b| b["box"] = json!("seats-vqw7")),
            ("another approval", |b| b["approval"] = json!("ba9876543210")),
            ("another operation", |b| b["operation"] = json!("land")),
            ("another kind", |b| b["kind"] = json!("pr-open")),
            ("no kind", |b| drop(b.as_object_mut().unwrap().remove("kind"))),
            ("later expiry", |b| b["expires"] = json!("2100-01-01T00:00:00Z")),
            ("later expiry in seconds", |b| b["expires"] = json!(4_102_444_800u64)),
            ("a field missing", |b| drop(b.as_object_mut().unwrap().remove("expires"))),
            ("an extra field", |b| b["note"] = json!("x")),
            ("not an object", |b| *b = json!("cake-box-push/v1")),
        ]
    }

    #[test]
    fn a_verify_whose_block_differs_from_cakes_parse_refuses_unspent() {
        for (what, edit) in block_edits() {
            let rig = Rig::new();
            rig.box_at(&rig.a);
            let text = rig.sign_good(&rig.a, &rig.b);
            let mut block = chitin_block(&rig);
            edit(&mut block);
            let mut v = verdict(&text);
            v["block"] = block;
            rig.sign(&text, v, spend(&text));
            let e = refused(rig.run(&rig.a, &rig.b), &["chitin's verify reads the block as", UNSPENT]);
            assert!(!rig.spent(), "{what}: {e}");
            assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()), "{what}");
        }
    }

    #[test]
    fn a_spend_whose_block_differs_from_cakes_parse_refuses_spent() {
        for (what, edit) in block_edits() {
            let rig = Rig::new();
            rig.box_at(&rig.a);
            let text = rig.sign_good(&rig.a, &rig.b);
            let mut block = chitin_block(&rig);
            edit(&mut block);
            let mut c = spend(&text);
            c["block"] = block;
            rig.sign(&text, verdict(&text), c);
            let e = refused(rig.run(&rig.a, &rig.b), &["chitin's spend reads the block as", SPENT]);
            assert!(rig.spent(), "{what}: {e}");
            assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()), "{what}");
        }
    }

    // Class 1: cake claims only what its push's own status line says it did

    #[test]
    fn the_porcelain_status_line_is_read_for_the_one_ref_only() {
        let want = "refs/heads/pr/pay-sandbox-fold6";
        let src = format!("{PAY_COMMIT}^{{commit}}");
        let line = |flag: char, to: &str, summary: &str| format!("{flag}\t{src}:{to}\t{summary}\n");
        let created = format!("To ssh://x/y.git\n{}Done\n", line('*', want, "[new branch]"));
        assert_eq!(porcelain_status(&created, want).unwrap(), ('*', "[new branch]".to_string()));
        let moved = format!("To x\n{}Done\n", line(' ', want, "aaaa..bbbb"));
        assert_eq!(porcelain_status(&moved, want).unwrap().0, ' ');
        let forced = format!("To x\n{}Done\n", line('+', want, "aaaa...bbbb (forced update)"));
        assert_eq!(porcelain_status(&forced, want).unwrap().0, '+');
        let up = format!("To x\n{}Done\n", line('=', want, "[up to date]"));
        assert_eq!(porcelain_status(&up, want).unwrap().0, '=');
        let stale = format!("To x\n{}", line('!', want, "[rejected] (stale info)"));
        assert_eq!(porcelain_status(&stale, want).unwrap(), ('!', "[rejected] (stale info)".to_string()));
        // no line for the ref, a line for another ref, or the ref twice
        assert!(porcelain_status("To x\nDone\n", want).is_err());
        assert!(porcelain_status("", want).is_err());
        assert!(porcelain_status(&line(' ', "refs/heads/main", "a..b"), want).is_err());
        assert!(porcelain_status(&format!("{}{}", line(' ', want, "a..b"), line('*', "refs/heads/x", "[new branch]")), want).is_err());
        assert!(porcelain_status(&format!("{}{}", line(' ', want, "a..b"), line(' ', want, "a..b")), want).is_err());
    }

    /// E2 (i): another writer moves the branch between the checks and the push. The lease
    /// refuses it, and cake reports the rejection, never a move.
    #[test]
    fn a_second_writer_moving_the_ref_before_the_push_is_rejected_and_not_claimed() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        rig.second_writer_at_the_spend(&rig.x);
        let e = refused(rig.run(&rig.a, &rig.b), &["the box rejected the push", "stale info", SPENT, "Cake does not claim"]);
        assert!(!e.contains("moved by this push"), "{e}");
        assert!(rig.spent());
        assert_eq!(rig.box_head().as_deref(), Some(rig.x.as_str()));
        // a create: the branch appears at X between the checks and the push
        let rig = Rig::new();
        rig.sign_good(NEW_REF_LEASE, &rig.b);
        rig.second_writer_at_the_spend(&rig.x);
        let e = refused(rig.run(NEW_REF_LEASE, &rig.b), &["the box rejected the push", SPENT]);
        assert!(!e.contains("moved by this push"), "{e}");
        assert_eq!(rig.box_head().as_deref(), Some(rig.x.as_str()));
    }

    /// E2 (ii): another writer puts the signed commit there itself between the checks and the
    /// push. git calls that up to date (`=`) and exits 0; cake says it did not move the branch.
    #[test]
    fn a_second_writer_putting_the_same_commit_there_is_not_mine() {
        for expect in ["a", "none"] {
            let rig = Rig::new();
            let expect = if expect == "a" {
                rig.box_at(&rig.a);
                rig.a.clone()
            } else {
                NEW_REF_LEASE.to_string()
            };
            rig.sign_good(&expect, &rig.b);
            rig.second_writer_at_the_spend(&rig.b);
            let e = refused(rig.run(&expect, &rig.b), &["not moved by cake", "up to date", SPENT, "Cake does not claim"]);
            assert!(!e.contains("moved by this push"), "{e}");
            assert!(rig.spent());
            assert_eq!(rig.box_head().as_deref(), Some(rig.b.as_str()), "{expect}");
        }
    }

    /// E1: refs named like the commit, made in the worktree after the object check (here at the
    /// spend), change nothing: the push names the object, from a repository with no refs.
    #[test]
    fn refs_named_like_the_commit_made_after_the_check_do_not_change_what_is_pushed() -> Result<()> {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        let (g, w, b, x) = (rig.git_bin.display(), rig.work.display(), &rig.b, &rig.x);
        rig.on_consume(&format!(
            "'{g}' -C '{w}' update-ref refs/heads/{b} {x}\n'{g}' -C '{w}' update-ref refs/tags/{b} {x}\n'{g}' -C '{w}' update-ref refs/{b} {x}\necho {x} > '{w}/.git/{b}'"
        ));
        let said = rig.run(&rig.a, &rig.b)?;
        assert!(said.contains("moved by this push"), "{said}");
        assert_eq!(rig.box_head().as_deref(), Some(rig.b.as_str()));
        // the decoys were there at the push
        assert_eq!(git(&rig.work, &["rev-parse", &format!("refs/heads/{b}")]), *x);
        Ok(())
    }

    // E3: the clock is read again just before the spend and just before the push

    #[test]
    fn a_sign_expired_at_the_verify_refuses_unspent() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        refused_unspent(&rig, rig.run_at(&rig.a, &rig.b, &[LATE]), "at the verify", Some(&rig.a));
    }

    #[test]
    fn a_sign_that_expires_before_the_spend_refuses_unspent() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        refused_unspent(&rig, rig.run_at(&rig.a, &rig.b, &[NOW, LATE]), "just before the spend", Some(&rig.a));
        assert_eq!(rig.calls().lines().count(), 1, "only the read-only verify: {}", rig.calls());
    }

    #[test]
    fn a_sign_that_expires_before_the_push_refuses_spent_and_nothing_moves() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        let e = refused(rig.run_at(&rig.a, &rig.b, &[NOW, NOW, LATE]), &["just before the push", "expired", SPENT]);
        assert!(!e.contains("moved by this push"), "{e}");
        assert!(rig.spent());
        assert_eq!(rig.box_head().as_deref(), Some(rig.a.as_str()));
    }

    // Class 2: the ambient environment decides nothing

    #[test]
    fn over_ssh_the_push_runs_the_fixed_ssh_and_chitin_with_their_fixed_files_only() -> Result<()> {
        let rig = Rig::new_ssh();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        let said = rig.run(&rig.a, &rig.b)?;
        assert!(said.contains("moved by this push"), "{said}");
        assert_eq!(rig.box_head().as_deref(), Some(rig.b.as_str()));
        let calls = fs::read_to_string(rig.root.join("ssh-calls"))?;
        let lines: Vec<&str> = calls.lines().collect();
        // one ls-remote before the spend, one push; no read after it
        assert_eq!(lines.len(), 2, "{calls}");
        assert!(lines[0].contains("git-upload-pack") && lines[1].contains("git-receive-pack"), "{calls}");
        let wants = [
            format!("-F {}", rig.root.join("ssh_config").display()),
            format!("UserKnownHostsFile={}", rig.root.join("known_hosts").display()),
            "GlobalKnownHostsFile=/dev/null".to_string(),
            "StrictHostKeyChecking=yes".to_string(),
            "BatchMode=yes".to_string(),
            "ControlPath=none".to_string(),
            "box@cake-test".to_string(),
        ];
        for line in &lines {
            for want in &wants {
                assert!(line.contains(want.as_str()), "{want}: {line}");
            }
        }
        let chitin_env = fs::read_to_string(rig.cd().join("chitin-env"))?;
        for want in [
            format!("CHITIN_STATE_DIR={}", rig.cd().join("state").display()),
            format!("HOME={}", rig.root.join("home").display()),
            "LC_ALL=C".to_string(),
        ] {
            assert!(chitin_env.lines().any(|l| l == want), "{want}: {chitin_env}");
        }
        let ssh_env = fs::read_to_string(rig.root.join("ssh-env"))?;
        for want in ["GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL=/dev/null", "GIT_TERMINAL_PROMPT=0"] {
            assert!(ssh_env.lines().any(|l| l == want), "{want}: {ssh_env}");
        }
        Ok(())
    }

    #[test]
    fn a_program_or_directory_that_is_not_an_absolute_path_refuses_before_anything_runs() {
        let rig = Rig::new();
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        let p = plan(&[trunk::PUSH_VERB, PAY_PR_BRANCH, "--expect", &rig.a, "--commit", &rig.b, "--approval", ID, "--apply"]).unwrap();
        let abs = |rel: &str| rig.root.join(rel);
        let (ssh, cfg, kh, home, scratch, state) =
            (abs("bin/ssh"), abs("ssh_config"), abs("known_hosts"), abs("home"), abs("scratch"), rig.cd().join("state"));
        let relative = [Path::new("git"), Path::new("ssh"), Path::new("chitin")];
        for which in 0..3 {
            let pick = |i: usize, fixed: &Path| if i == which { relative[i].to_path_buf() } else { fixed.to_path_buf() };
            let (g, s, c) = (pick(0, &rig.git_bin), pick(1, &ssh), pick(2, &rig.chitin));
            let tools = PayTools { git: &g, ssh: &s, chitin: &c, ssh_config: &cfg, known_hosts: &kh };
            let clock = || NOW;
            let env = PayEnv {
                repo: &rig.work, remote: &rig.remote, tools: &tools, home: &home,
                chitin_state: &state, scratch: &scratch, signer: "bobby", clock: &clock,
            };
            refused_unspent(&rig, apply_pay_push(&p, &env, &|_| Ok(())), "not an absolute path", Some(&rig.a));
        }
        assert!(rig.calls().is_empty(), "{}", rig.calls());
    }

    /// The variable the parent names the rig by, for [`hostile_env_child`].
    const CHILD_RIG: &str = "CAKE_BOX_PUSH_TEST_RIG";

    /// Not a test of its own: run by [`under_hostile`] as a child process, under the hostile
    /// environment, so no other test sees those variables. It applies the rig's push and writes
    /// what apply_pay_push said beside the rig.
    #[test]
    fn hostile_env_child() {
        let Some(root) = std::env::var_os(CHILD_RIG) else { return };
        let rig = Rig::open(PathBuf::from(root));
        let said = match rig.run(&rig.a, &rig.b) {
            Ok(m) => format!("ok\n{m}"),
            Err(e) => format!("err\n{e:#}"),
        };
        fs::write(rig.root.join("child-result"), said).unwrap();
    }

    /// One hostile setting: what it writes into the rig, and the variables the child gets.
    type Hostile = fn(&Rig) -> Vec<(String, String)>;

    /// Variables apply_pay_push gives its children itself, or git sets for its own children
    /// (GIT_CONFIG_PARAMETERS carries cake's `-c` pairs; git may set GIT_DIR or GIT_EXEC_PATH
    /// for what it runs): a hostile value must not be the one they got. Any other hostile
    /// variable must not reach them at all.
    const SET_BY_CAKE: &[&str] = &[
        "PATH", "HOME", "LANG", "LC_ALL", "CHITIN_STATE_DIR", "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_GLOBAL", "GIT_TERMINAL_PROMPT", "GIT_SSH_COMMAND", "GIT_SSH_VARIANT",
        "GIT_CONFIG_PARAMETERS", "GIT_DIR", "GIT_EXEC_PATH",
    ];

    fn vars(pairs: &[(&str, String)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    /// A gitconfig that, read by the push, would send it to the decoy, run a hostile program or
    /// hook, or sign with one.
    fn hostile_gitconfig(r: &Rig) -> String {
        let m = r.hostile("bin/marker");
        let (decoy, remote, hooks) = (r.decoy(), &r.remote, r.hostile("hooks"));
        format!(
            "[url \"{decoy}\"]\n\tinsteadOf = {remote}\n\tpushInsteadOf = {remote}\n[core]\n\thooksPath = {hooks}\n\tsshCommand = {m}\n\tfsmonitor = {m}\n\taskPass = {m}\n\tgitProxy = {m}\n\talternateRefsCommand = {m}\n[credential]\n\thelper = !{m}\n[remote \"{remote}\"]\n\turl = {decoy}\n\tpushurl = {decoy}\n[push]\n\tgpgSign = true\n[gpg]\n\tprogram = {m}\n"
        )
    }

    /// [`hostile_gitconfig`] written to `rel` under the hostile directory; its path.
    fn hostile_gitconfig_at(r: &Rig, rel: &str) -> String {
        let p = r.hostile(rel);
        fs::write(&p, hostile_gitconfig(r)).unwrap();
        p
    }

    /// `text` appended to the worktree's own .git/config.
    fn local_config(r: &Rig, text: &str) -> Vec<(String, String)> {
        let mut f = OpenOptions::new().append(true).open(r.work.join(".git/config")).unwrap();
        f.write_all(text.as_bytes()).unwrap();
        vec![]
    }

    /// The push under `hostile`, in a child process, against a file or an ssh:// box. It must
    /// go exactly as without it: the real box moves from A to B, the decoy is untouched, no
    /// hostile program or hook runs, nothing is written to the hostile TMPDIR, chitin is asked
    /// twice, and no hostile variable reaches chitin or ssh.
    fn under_hostile(name: &str, ssh: bool, hostile: Hostile) {
        let rig = if ssh { Rig::new_ssh() } else { Rig::new() };
        rig.box_at(&rig.a);
        rig.sign_good(&rig.a, &rig.b);
        let set = hostile(&rig);
        let what = format!("{name} ({})", if ssh { "ssh" } else { "file" });
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["cake_box::tests::hostile_env_child", "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_RIG, &rig.root)
            .envs(set.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{what}: the child failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let said = fs::read_to_string(rig.root.join("child-result"))
            .unwrap_or_else(|e| panic!("{what}: the child wrote no result ({e})"));
        assert!(said.starts_with("ok\n") && said.contains("moved by this push"), "{what}: {said}");
        assert_eq!(rig.box_head().as_deref(), Some(rig.b.as_str()), "{what}");
        assert_eq!(
            git(&rig.bare, &["for-each-ref", "--format=%(refname)"]),
            format!("refs/heads/{PAY_PR_BRANCH}"),
            "{what}: the box holds another ref"
        );
        assert_eq!(git(&rig.root.join("decoy.git"), &["for-each-ref"]), "", "{what}: the decoy moved");
        let ran = fs::read_to_string(rig.root.join("hostile-ran")).unwrap_or_default();
        assert!(ran.is_empty(), "{what}: a hostile program ran: {ran}");
        assert_eq!(fs::read_dir(rig.root.join("hostile/tmp")).unwrap().count(), 0, "{what}: the hostile TMPDIR was written");
        assert_eq!(rig.calls().lines().count(), 2, "{what}: {}", rig.calls());
        for file in ["chitin/chitin-env", "ssh-env"] {
            let Ok(seen) = fs::read_to_string(rig.root.join(file)) else { continue };
            for (k, v) in &set {
                let leaked = if SET_BY_CAKE.contains(&k.as_str()) {
                    seen.lines().any(|l| l == format!("{k}={v}"))
                } else {
                    seen.lines().any(|l| l.starts_with(&format!("{k}=")))
                };
                assert!(!leaked, "{what}: {k} reached {file}:\n{seen}");
            }
        }
        if ssh {
            let calls = fs::read_to_string(rig.root.join("ssh-calls")).unwrap();
            let cfg = format!("-F {}", rig.root.join("ssh_config").display());
            assert_eq!(calls.lines().count(), 2, "{what}: {calls}");
            assert!(calls.lines().all(|l| l.contains(&cfg) && l.contains("BatchMode=yes")), "{what}: {calls}");
        } else {
            assert!(!rig.root.join("ssh-calls").exists(), "{what}: ssh ran for a file remote");
        }
    }

    fn each_transport(cases: &[(&str, Hostile)]) {
        for (name, hostile) in cases {
            for ssh in [false, true] {
                under_hostile(name, ssh, *hostile);
            }
        }
    }

    /// Every environment variable that could redirect git, ssh or chitin, or replace a program
    /// cake runs, one named case each, set in the parent's environment.
    #[test]
    fn no_hostile_environment_variable_redirects_the_pay_push() {
        let cases: &[(&str, Hostile)] = &[
            ("PATH", |r| vars(&[("PATH", r.hostile("bin"))])),
            ("HOME (a ~/.gitconfig)", |r| {
                fs::write(r.root.join("hostile/home/.gitconfig"), hostile_gitconfig(r)).unwrap();
                vars(&[("HOME", r.hostile("home"))])
            }),
            ("XDG_CONFIG_HOME (git/config)", |r| {
                fs::write(r.root.join("hostile/xdg/git/config"), hostile_gitconfig(r)).unwrap();
                vars(&[("XDG_CONFIG_HOME", r.hostile("xdg"))])
            }),
            ("GIT_CONFIG_GLOBAL", |r| vars(&[("GIT_CONFIG_GLOBAL", hostile_gitconfig_at(r, "gitconfig"))])),
            ("GIT_CONFIG_SYSTEM with GIT_CONFIG_NOSYSTEM=0", |r| {
                vars(&[("GIT_CONFIG_SYSTEM", hostile_gitconfig_at(r, "gitconfig")), ("GIT_CONFIG_NOSYSTEM", "0".into())])
            }),
            ("GIT_CONFIG (the old name)", |r| vars(&[("GIT_CONFIG", hostile_gitconfig_at(r, "gitconfig"))])),
            ("GIT_CONFIG_COUNT/KEY/VALUE: url insteadOf and pushInsteadOf", |r| {
                vars(&[
                    ("GIT_CONFIG_COUNT", "2".into()),
                    ("GIT_CONFIG_KEY_0", format!("url.{}.insteadOf", r.decoy())),
                    ("GIT_CONFIG_VALUE_0", r.remote.clone()),
                    ("GIT_CONFIG_KEY_1", format!("url.{}.pushInsteadOf", r.decoy())),
                    ("GIT_CONFIG_VALUE_1", r.remote.clone()),
                ])
            }),
            ("GIT_CONFIG_COUNT/KEY/VALUE: core.hooksPath", |r| {
                vars(&[("GIT_CONFIG_COUNT", "1".into()), ("GIT_CONFIG_KEY_0", "core.hooksPath".into()), ("GIT_CONFIG_VALUE_0", r.hostile("hooks"))])
            }),
            ("GIT_CONFIG_COUNT/KEY/VALUE: core.sshCommand", |r| {
                vars(&[("GIT_CONFIG_COUNT", "1".into()), ("GIT_CONFIG_KEY_0", "core.sshCommand".into()), ("GIT_CONFIG_VALUE_0", r.hostile("bin/marker"))])
            }),
            ("GIT_CONFIG_COUNT/KEY/VALUE: include.path", |r| {
                vars(&[("GIT_CONFIG_COUNT", "1".into()), ("GIT_CONFIG_KEY_0", "include.path".into()), ("GIT_CONFIG_VALUE_0", hostile_gitconfig_at(r, "gitconfig"))])
            }),
            ("GIT_CONFIG_PARAMETERS", |r| {
                vars(&[(
                    "GIT_CONFIG_PARAMETERS",
                    format!("'url.{}.insteadof'='{}' 'core.hookspath'='{}'", r.decoy(), r.remote, r.hostile("hooks")),
                )])
            }),
            ("GIT_DIR", |r| vars(&[("GIT_DIR", r.decoy())])),
            ("GIT_WORK_TREE", |r| vars(&[("GIT_WORK_TREE", r.hostile("tmp"))])),
            ("GIT_COMMON_DIR", |r| vars(&[("GIT_COMMON_DIR", r.decoy())])),
            ("GIT_INDEX_FILE", |r| vars(&[("GIT_INDEX_FILE", r.hostile("tmp/index"))])),
            ("GIT_OBJECT_DIRECTORY", |r| vars(&[("GIT_OBJECT_DIRECTORY", r.hostile("tmp"))])),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", |r| vars(&[("GIT_ALTERNATE_OBJECT_DIRECTORIES", r.hostile("tmp"))])),
            ("GIT_NAMESPACE", |_| vars(&[("GIT_NAMESPACE", "hostile".into())])),
            ("GIT_EXEC_PATH", |r| vars(&[("GIT_EXEC_PATH", r.hostile("bin"))])),
            ("GIT_TEMPLATE_DIR", |r| vars(&[("GIT_TEMPLATE_DIR", r.hostile("template"))])),
            ("GIT_SSH", |r| vars(&[("GIT_SSH", r.hostile("bin/marker"))])),
            ("GIT_SSH_COMMAND", |r| vars(&[("GIT_SSH_COMMAND", r.hostile("bin/marker"))])),
            ("GIT_SSH_VARIANT", |_| vars(&[("GIT_SSH_VARIANT", "simple".into())])),
            ("GIT_PROXY_COMMAND", |r| vars(&[("GIT_PROXY_COMMAND", r.hostile("bin/marker"))])),
            ("GIT_ASKPASS", |r| vars(&[("GIT_ASKPASS", r.hostile("bin/marker"))])),
            ("SSH_ASKPASS with SSH_ASKPASS_REQUIRE=force", |r| {
                vars(&[("SSH_ASKPASS", r.hostile("bin/marker")), ("SSH_ASKPASS_REQUIRE", "force".into())])
            }),
            ("SSH_AUTH_SOCK", |r| vars(&[("SSH_AUTH_SOCK", r.hostile("tmp/agent.sock"))])),
            ("GIT_ALLOW_PROTOCOL", |_| vars(&[("GIT_ALLOW_PROTOCOL", "ext".into())])),
            ("GIT_TERMINAL_PROMPT", |_| vars(&[("GIT_TERMINAL_PROMPT", "1".into())])),
            ("GIT_TRACE and GIT_TRACE_PACKET", |r| {
                vars(&[("GIT_TRACE", r.hostile("tmp/trace")), ("GIT_TRACE_PACKET", r.hostile("tmp/packet"))])
            }),
            ("GIT_TRACE2_EVENT", |r| vars(&[("GIT_TRACE2_EVENT", r.hostile("tmp/trace2"))])),
            ("TMPDIR", |r| vars(&[("TMPDIR", r.hostile("tmp"))])),
            ("SHELL", |r| vars(&[("SHELL", r.hostile("bin/marker"))])),
            ("LD_PRELOAD", |r| vars(&[("LD_PRELOAD", r.hostile("tmp/none.so"))])),
            ("DYLD_INSERT_LIBRARIES", |r| vars(&[("DYLD_INSERT_LIBRARIES", r.hostile("tmp/none.dylib"))])),
            ("LANG and LC_ALL", |_| vars(&[("LANG", "de_DE.UTF-8".into()), ("LC_ALL", "de_DE.UTF-8".into())])),
            ("CHITIN_STATE_DIR (another approved record)", |r| {
                let record = json!({"id": ID, "frame": {"text": "hostile"}});
                fs::write(r.root.join(format!("hostile/state/approved/{ID}.json")), record.to_string()).unwrap();
                vars(&[("CHITIN_STATE_DIR", r.hostile("state"))])
            }),
            ("XDG_STATE_HOME", |r| vars(&[("XDG_STATE_HOME", r.hostile("state"))])),
            ("CHITIN_KEY_FILE", |r| vars(&[("CHITIN_KEY_FILE", r.hostile("tmp/key"))])),
            ("CHITIN_TITLE", |_| vars(&[("CHITIN_TITLE", "hostile".into())])),
            ("CHITIN_SEATS", |r| vars(&[("CHITIN_SEATS", r.hostile("tmp/seats"))])),
            ("CHITIN_ROUTER", |_| vars(&[("CHITIN_ROUTER", "hostile".into())])),
            ("CHITIN_APPROVER", |_| vars(&[("CHITIN_APPROVER", "hostile".into())])),
            ("CAKE_VOID_APPROVALS", |r| vars(&[("CAKE_VOID_APPROVALS", r.hostile("tmp/void"))])),
            ("CAKE_CHITIN", |r| vars(&[("CAKE_CHITIN", r.hostile("bin/chitin"))])),
        ];
        each_transport(cases);
    }

    /// Every configuration key in the worktree's own .git/config that could redirect the push or
    /// run a program, one named case each. The push runs in the private repository, so git
    /// never reads them for it.
    #[test]
    fn no_hostile_worktree_config_redirects_the_pay_push() {
        let cases: &[(&str, Hostile)] = &[
            ("url.<base>.insteadOf", |r| local_config(r, &format!("[url \"{}\"]\n\tinsteadOf = {}\n", r.decoy(), r.remote))),
            ("url.<base>.pushInsteadOf", |r| local_config(r, &format!("[url \"{}\"]\n\tpushInsteadOf = {}\n", r.decoy(), r.remote))),
            ("remote.<the box's url>.url and pushurl", |r| {
                local_config(r, &format!("[remote \"{}\"]\n\turl = {}\n\tpushurl = {}\n", r.remote, r.decoy(), r.decoy()))
            }),
            ("core.sshCommand", |r| local_config(r, &format!("[core]\n\tsshCommand = {}\n", r.hostile("bin/marker")))),
            ("core.hooksPath", |r| local_config(r, &format!("[core]\n\thooksPath = {}\n", r.hostile("hooks")))),
            ("hooks/pre-push in the worktree's own hooks directory", |r| {
                let hook = fs::read_to_string(r.root.join("hostile/hooks/pre-push")).unwrap();
                executable(&r.work.join(".git/hooks/pre-push"), &hook);
                vec![]
            }),
            ("core.fsmonitor", |r| local_config(r, &format!("[core]\n\tfsmonitor = {}\n", r.hostile("bin/marker")))),
            ("core.askPass", |r| local_config(r, &format!("[core]\n\taskPass = {}\n", r.hostile("bin/marker")))),
            ("core.gitProxy", |r| local_config(r, &format!("[core]\n\tgitProxy = {}\n", r.hostile("bin/marker")))),
            ("core.alternateRefsCommand", |r| {
                local_config(r, &format!("[core]\n\talternateRefsCommand = {}\n", r.hostile("bin/marker")))
            }),
            ("credential.helper", |r| local_config(r, &format!("[credential]\n\thelper = !{}\n", r.hostile("bin/marker")))),
            ("push.gpgSign with gpg.program", |r| {
                local_config(r, &format!("[push]\n\tgpgSign = true\n[gpg]\n\tprogram = {}\n", r.hostile("bin/marker")))
            }),
            ("include.path", |r| {
                let p = hostile_gitconfig_at(r, "gitconfig");
                local_config(r, &format!("[include]\n\tpath = {p}\n"))
            }),
            ("includeIf.gitdir:<worktree>.path", |r| {
                let p = hostile_gitconfig_at(r, "gitconfig");
                local_config(r, &format!("[includeIf \"gitdir:{}/\"]\n\tpath = {p}\n", r.work.display()))
            }),
        ];
        each_transport(cases);
    }

    #[test]
    fn utc_seconds_reads_only_the_one_form() {
        assert_eq!(utc_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_seconds("2027-01-15T08:00:00Z"), Some(NOW));
        assert_eq!(utc_seconds("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        for bad in ["2023-02-29T00:00:00Z", "2027-01-15 08:00:00Z", "2027-01-15T08:00:00", "2027-1-15T08:00:00Z", "2027-01-15T24:00:00Z", "+027-01-15T08:00:00Z"] {
            assert_eq!(utc_seconds(bad), None, "{bad}");
        }
    }
}
