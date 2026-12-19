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

/// The push of `commit` over `expect` to `remote`: the source is `<commit>^{commit}`, so git
/// reads it as an object id peeled to a commit, never as a local ref that happens to be named
/// like the sha.
fn pay_argv(remote: &str, expect: &str, commit: &str) -> Result<Vec<String>> {
    let source = format!("{commit}^{{commit}}");
    let push = trunk::Push {
        remote,
        branch: PAY_PR_BRANCH,
        lease: expect,
        source: &source,
    };
    let mut argv = vec!["git".into(), "-c".into(), "push.gpgSign=false".into()];
    argv.extend(trunk::push_args("cake box push", &push, trunk::ALWAYS)?);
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

/// Where [`apply_pay_push`] runs. The binary fixes every field (the current directory,
/// [`pay_remote`], `chitin` on PATH, chitin's state directory, Bobby, the clock); tests put local
/// bare repositories and a stand-in chitin here. Nothing on the command line or in the
/// environment changes the remote, the box, the ref or the chitin program.
pub struct PayEnv<'a> {
    /// the local repository the commit is pushed from
    pub repo: &'a Path,
    /// the box's bare repository
    pub remote: &'a str,
    /// the chitin program
    pub chitin: &'a Path,
    /// chitin's state directory, which holds approved/<id>.json
    pub chitin_state: &'a Path,
    /// the one signer whose sign moves the branch
    pub signer: &'a str,
    /// unix seconds, compared with the block's `expires`
    pub now: u64,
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
    reason: String,
}

fn chitin_verdict(env: &PayEnv, id: &str, commit: &str, consume: bool) -> Result<Verdict> {
    let mut cmd = Command::new(env.chitin);
    // the subject is the commit only: "expect: E" in the text would match git:E too
    cmd.args(["intent", "verify", id, "--subject", &format!("git:{commit}")]);
    if consume {
        cmd.args(["--consume", CONSUMER]);
    }
    let out = cmd
        .arg("--json")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("run {} intent verify", env.chitin.display()))?;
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

fn git_out(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("run git")?;
    ensure!(
        out.status.success(),
        "git {} finished with {}: {}",
        args.join(" "),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    String::from_utf8(out.stdout).context("git's answer is not UTF-8")
}

/// What the box holds at the pay branch now (`git ls-remote`), `None` when it is absent.
fn box_holds(env: &PayEnv) -> Result<Option<String>> {
    ensure!(
        !env.remote.is_empty() && !env.remote.starts_with('-'),
        "{:?} is not a remote",
        env.remote
    );
    let want = format!("refs/heads/{PAY_PR_BRANCH}");
    let listed = git_out(env.repo, &["ls-remote", env.remote, &want])?;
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
/// `rev-parse --verify --end-of-options <commit>^{commit}` gives exactly it.
fn local_commit_only(repo: &Path, commit: &str) -> Result<()> {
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

/// Push `pay` under its sign, the nine steps of cake-box-push/v1 in order:
/// 1. an approval id is required (the plan refuses `--apply` without one);
/// 2. the void list, read now (`not_void`);
/// 3. a read-only `chitin intent verify ID --subject git:C --json`: ok, the same id, the signer
///    `env.signer`, the stored text's sha256 the verdict's, a block equal to box, ref, E, C and ID
///    that has not expired, and `authorizes` not true;
/// 4. C is a commit in the local repository by object id only ([`local_commit_only`]);
/// 5. the box holds E (nothing when E is zeroes), and never already C;
/// 6. the spend, `--consume cake-box-push`: exit 0, ok, authorizes, `consumed.executor`
///    cake-box-push, and the id, signer and text digest of step 3;
/// 7. the void list again;
/// 8. one push, with E as the lease and `C^{commit}` as the source;
/// 9. the box holds C.
///
/// A refusal in 1–5 leaves the sign unspent; any failure from 6 on leaves it spent.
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
        anyhow::anyhow!("approval {id}: {why}. The sign is spent: this push needs a new sign")
    };

    // 2
    not_void(id).map_err(|e| unspent(format!("{e:#}")))?;

    // 3
    let v = chitin_verdict(env, id, commit, false).map_err(|e| unspent(format!("{e:#}")))?;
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
    if block.expires <= env.now {
        return Err(unspent("the sign has expired".into()));
    }
    if v.authorizes == Some(true) {
        return Err(unspent(
            "chitin's read-only verify says it authorizes; only a spend does".into(),
        ));
    }

    // 4
    local_commit_only(env.repo, commit).map_err(|e| unspent(format!("{e:#}")))?;

    // 5
    let before = box_holds(env).map_err(|e| unspent(format!("{e:#}")))?;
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
    let c = chitin_verdict(env, id, commit, true).map_err(|e| {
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

    // 7
    not_void(id).map_err(|e| spent(format!("{e:#}")))?;

    // 8
    let argv = pay_argv(env.remote, expect, commit).map_err(|e| spent(format!("{e:#}")))?;
    let status = Command::new(&argv[0])
        .arg("-C")
        .arg(env.repo)
        .args(&argv[1..])
        .stdin(Stdio::null())
        .status()
        .map_err(|e| spent(format!("git could not be run ({e})")))?;
    if !status.success() {
        return Err(spent(format!("the push finished with {status}")));
    }

    // 9
    let after = box_holds(env).map_err(|e| spent(format!("the box cannot be read after the push ({e:#})")))?;
    if after.as_deref() != Some(commit) {
        return Err(spent(format!(
            "after the push the box holds {} at {PAY_PR_BRANCH}, not {commit}",
            after.as_deref().unwrap_or("nothing")
        )));
    }
    Ok(format!(
        "{PAY_PR_BRANCH} on {} moved from {expect} to {commit} under approval {id}, spent as {CONSUMER}",
        env.remote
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
            assert!(
                argv.contains(&format!("--force-with-lease=refs/heads/pr/pay-sandbox-fold6:{expect}")),
                "{argv:?}"
            );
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
    use std::path::PathBuf;

    const ID: &str = "0123456789ab";
    const FAR: &str = "2099-01-01T00:00:00Z";
    /// 2027-01-15T08:00:00Z
    const NOW: u64 = 1_800_000_000;
    const UNSPENT: &str = "the sign was not spent";
    const SPENT: &str = "The sign is spent";

    /// chitin intent verify, as chitin#273 answers it (bash 3.2): verify.json for a read-only
    /// verify; for `--consume`, consume.json once, then "already consumed" with exit 1. Every call
    /// is logged to `calls`; with `void-on-consume` present, the spend also voids the id.
    const STAND_IN_CHITIN: &str = r#"#!/bin/bash
d=$(cd "$(dirname "$0")" && pwd)
id="$3"
echo "$*" >> "$d/calls"
case " $* " in
  *" --consume "*)
    if [ -f "$d/consumed-$id" ]; then
      echo "{\"ok\":false,\"id\":\"$id\",\"reason\":\"already consumed by cake-box-push under id $id\"}"
      exit 1
    fi
    : > "$d/consumed-$id"
    if [ -f "$d/void-on-consume" ]; then echo "$id" >> "$d/void"; fi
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

    struct Rig {
        _dir: tempfile::TempDir,
        work: PathBuf,
        bare: PathBuf,
        chitin: PathBuf,
        a: String,
        b: String,
        /// a third commit, signed for by nothing
        x: String,
    }

    impl Rig {
        fn new() -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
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
            fs::write(&chitin, STAND_IN_CHITIN).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&chitin, fs::Permissions::from_mode(0o755)).unwrap();
            }
            fs::write(cd.join("void"), "").unwrap();
            let [a, b, x] = <[String; 3]>::try_from(ids).unwrap();
            Rig { work, bare: root.join("box.git"), chitin, a, b, x, _dir: dir }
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
            let state = self.cd().join("state");
            let remote = self.bare.to_str().unwrap().to_string();
            let env = PayEnv {
                repo: &self.work,
                remote: &remote,
                chitin: &self.chitin,
                chitin_state: &state,
                signer: "bobby",
                now: NOW,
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

    fn verdict(text: &str) -> Value {
        json!({"ok": true, "id": ID, "signer": "bobby", "text_sha256": crate::pins::sha256(text)})
    }

    fn spend(text: &str) -> Value {
        json!({
            "ok": true, "id": ID, "signer": "bobby", "text_sha256": crate::pins::sha256(text),
            "authorizes": true, "consumed": {"executor": "cake-box-push"}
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
