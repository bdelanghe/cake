//! `cake signed-serve`: send on Bobby's signature. cake never sends on its own; this acts only on a
//! chitin message from `bobby` (signed with his Secure Enclave key, or his passkey on /approve:
//! chitin verifies both before the message reaches the inbox) whose text is exactly
//!
//!     cake serve <owner/repo> <slice> plan <sha256>
//!
//! naming one slice and that slice's plan sha256 (the dry run `serve pr --update --github gh
//! --only <slice>` prints it; `cake signed-orders` lists the lines). For that slice only, and only
//! for a repo in the targets file, it bakes the slice's branch from the pinned wip, pushes it
//! (`pr/*`, `stack/*` or `cake/*`, through the repo's pre-push hook), serves it
//! with `--expect-plan` (so a changed plan is refused, nothing sent) and replies to the sender with the
//! PR link. Every message is answered once and acked; processed ids are kept in the state dir.
//!
//! One order may cover a whole plan instead of one slice (docs/signing.md):
//!
//!     cake serve <owner/repo> all <N> slices plan <sha256>
//!
//! where N is the number of slices and the sha256 is the plan order's hash (`plan_order_hash`):
//! over the whole-plan request hash and, per slice, its branch, the commit origin holds for that
//! branch, the commit `cake bake` makes for it, and the slice's own request hash. It is refused,
//! nothing sent, unless N is the plan's slice count, every slice can be served, and the hash
//! recomputed here is the signed one. Then every slice is carried out in plan order by the
//! per-slice steps above, each held to the values that were hashed (the kept request hash is its
//! `--expect-plan`, the kept commit is what is pushed, the kept origin commit is the push's
//! lease), stopping at the first that fails.
//!
//! A target that names its wip `branch` puts the wip in the plan order too: the hash covers the
//! branch, the commit origin holds for it and the pinned wip. When origin holds another commit
//! there, the pinned wip is force-pushed to it first, before any stack or slice is touched, leased
//! on the hashed commit, which the serving clone keeps on a `backup/wip-origin-*` branch, through
//! `cake_core::trunk::wip_push_args` (never a trunk), and only on bobby's own order; origin moved
//! since the listing refuses the whole order with nothing sent.
//!
//! A target whose `wip` is itself a branch (`wip = "wip/<name>"`) is that branch's wip too: its plan
//! order names a wip commit, which need not be origin's head (`signed-orders --wip <commit>` lists
//! one for a cut not pushed yet, which must be in the serving clone). The order's hash covers the
//! branch, origin's commit and the named one, and carrying it out force-pushes the named commit there
//! first, by the same leased push on bobby's own order alone, origin's old commit kept on
//! `backup/wip-origin-*` before it is sent. One signature both moves the wip and serves the slices.
//!
//! A top-level `senders = [...]` in the targets file widens who may order (default `["bobby"]`):
//! serving only opens a PR, which is easy to pull back, and merging still needs Bobby's approval.
//!
//! A third order pushes one pull request's branch that `cake stand --merge` stood:
//!
//!     cake stand <owner/repo> <branch> <old> <new>
//!
//! with both full commit ids. It is carried out only on `bobby`'s own signature ([`STAND_SIGNER`];
//! `senders` neither widens nor narrows it), and only as a leased fast-forward from `old` to `new`
//! that every check in `carry_out_stand` holds (docs/signing.md, "Pushing a stood pull request
//! branch in Empathic").
//!
//! A stand-push order moves a stood wip the same way, on `bobby`'s own signature alone. It has two
//! forms: `cake stand-push <owner/repo> <wip branch> <lease> <tip>` for a wip flattened to one
//! commit with the same content, and a longer text for a wip that main was merged into, which says
//! what changed (`signed_stand_merge.rs`).
//!
//! A fourth order, `up-to-main <name>...`, starts the machine's deploy pipeline for those cakes
//! and follows them on the same conversation until what runs is their stood wip (see
//! `signed_up_to_main.rs`). It needs no signature (it only opens pull requests) and is gated by
//! `senders` like a serve; the targets file's `[up_to_main]` table says where the pipeline is.
//!
//! The inbox is chitin's (`chitin inbox serve --as <title>` keeps it; `chitin inbox --json` reads it).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use cake_sign::delegation::Act;
use serde::Deserialize;
use serde_json::Value;

#[path = "signed_delegated.rs"]
mod delegated;
pub use delegated::Delegated;

#[path = "signed_ready.rs"]
pub mod ready;

#[derive(Clone, Debug, Deserialize)]
pub struct Target {
    /// `owner/name` on GitHub
    pub repo: String,
    /// a clone of it, with the wip commit present
    pub clone: PathBuf,
    /// quick checks (a shell command, e.g. `cargo fmt --all --check`, or a scoped check, `cake_core::gate`) run on every slice's
    /// tree before its branch is written or pushed; the first to fail stops the slice. Empty: none
    #[serde(default)]
    pub checks: Vec<cake_core::gate::Declared>,
    /// the plan (a cut file): its path in the wip; `signed_plan::pin` puts its copy of it here
    #[serde(default = "crate::signed_plan::live")]
    pub plan: PathBuf,
    /// the plan's path in the wip, kept for what is shown, and why it could not be read there
    #[serde(skip)]
    pub source: String,
    #[serde(skip)]
    pub unread: Option<String>,
    /// the pins (`cake.pins` beside the plan in the wip): `signed_plan::pin` puts its copy here, or
    /// names a file that does not exist when the wip has none. Never the serving clone's own file.
    #[serde(skip)]
    pub pins: PathBuf,
    /// the wip commit the plan was iced on (pinned: a later wip push changes nothing here), or a
    /// wip branch (`wip/*`), read at origin's head when orders are listed (`signed_plan::Wip`)
    pub wip: String,
    /// the wip's branch on origin (`wip/*`). Named, a plan order also pushes the pinned wip there,
    /// first, leased on the commit origin held when it was listed (docs/signing.md); absent, no
    /// order pushes the wip.
    pub branch: Option<String>,
    /// the branch `wip` named, when it named one; `wip` is then the commit it was read at, which
    /// every order for this target names (`... wip <commit> plan <sha256>`)
    #[serde(skip)]
    pub wip_branch: Option<String>,
    /// each slice's intent from the cycles (`serve pr --intents`); absent = the wip's records alone.
    /// An order's hash covers the text rendered from it, so a changed map refuses the order.
    pub intents: Option<PathBuf>,
    /// where the pinned wip is when this clone does not have it (a box with no push credentials):
    /// `signed_plan::pin` fetches it from there and holds it to the pinned commit
    #[serde(rename = "box", default)]
    pub from_box: Option<crate::signed_plan::WipBox>,
}

impl Target {
    /// The `serve pr` arguments every dry run and send of this target shares, so what is hashed
    /// and what is sent are rendered from the same inputs.
    fn serve_args(&self, repo: &str) -> Vec<String> {
        let mut a: Vec<String> = ["serve", "pr", "--github-repo", repo, "--update"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // Signed serving approves and sends each slice by its exact request hash, then sends
        // the native stack requests. Keep link resolution out of those per-slice orders.
        a.extend(["--github".into(), "gh".into(), "--keep-stack-lines".into()]);
        a.extend(["--plan".into(), self.plan.to_string_lossy().to_string()]);
        a.extend(["--wip".into(), self.wip.clone()]);
        if !self.pins.as_os_str().is_empty() {
            a.extend(["--pins".into(), self.pins.to_string_lossy().to_string()]);
        }
        if let Some(m) = &self.intents {
            a.extend(["--intents".into(), m.to_string_lossy().to_string()]);
        }
        a
    }

    /// What an order for this target names before `plan`: ` wip <commit>` when its wip is a
    /// branch (the commit it was read at, so the signature names what is baked), else nothing.
    fn order_wip(&self) -> String {
        self.wip_branch
            .as_ref()
            .map_or(String::new(), |_| format!(" wip {}", self.wip))
    }

    /// The wip as a listing shows it: the commit, and the branch it was read from when there is one.
    fn wip_shown(&self) -> String {
        match &self.wip_branch {
            Some(b) => format!("{} (origin's head of {b}, read just now)", self.wip),
            None => self.wip.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Targets {
    #[serde(rename = "target", default)]
    pub targets: Vec<Target>,
    /// the chitin seats whose order moves a slice (default: bobby alone). Bobby, 2026-11-12: "for cake I
    /// don't want to sign everything in chitin it's easy to pull these prs back if we don't like them so we
    /// should iterate": a served PR is only opened, never merged (merging stays on his own signature, which `cake land` asks for),
    /// so a fleet seat he names here may order one. The plan sha check is unchanged for every sender.
    #[serde(default = "default_senders")]
    pub senders: Vec<String>,
    /// the standing delegation's files and whether a covered order is carried out
    /// (`signed_delegated.rs`); set by `cake signed-serve` from its state dir, never read from
    /// the targets file. `None`: a sender `senders` does not list is acked unread, as before.
    #[serde(skip)]
    pub delegation: Option<Delegated>,
    /// the cake hub a stand-push goes through: its loopback address (`--hub
    /// http://127.0.0.1:PORT`, with `CAKE_HUB_KEY_FILE` naming its key), set by `cake
    /// signed-serve`, never read from the targets file. `None`: a stand-push is refused, since it
    /// is made over GitHub's API in this process (`cake_gh::git_data`), never by git or gh.
    #[serde(skip)]
    pub hub: Option<String>,
    /// where `up-to-main <name>...` starts and reads the deploy pipeline (`signed_up_to_main.rs`);
    /// with no `[up_to_main]` table the order is answered "not configured"
    #[serde(default)]
    pub up_to_main: Option<up_to_main::UpToMain>,
}

#[path = "signed_up_to_main.rs"]
pub mod up_to_main;

fn default_senders() -> Vec<String> {
    vec!["bobby".to_string()]
}

#[path = "signed_each.rs"]
mod each;

#[path = "signed_stand_merge.rs"]
pub mod stand_merge;

/// One approval: what bobby signed. Either one slice, or every slice of one plan.
#[derive(Debug, PartialEq)]
pub enum Order {
    /// `cake serve <repo> <slice> [wip <commit>] plan <sha256>`: one slice; the hash is that
    /// slice's dry run's. `wip`: the commit a target whose wip is a branch was listed at.
    Slice {
        repo: String,
        slice: String,
        wip: Option<String>,
        plan_sha256: String,
    },
    /// `cake serve <repo> all <N> slices [wip <commit>] plan <sha256>`: all N slices of the plan;
    /// the hash is the plan order's (`plan_order_hash`).
    Plan {
        repo: String,
        slices: usize,
        wip: Option<String>,
        plan_sha256: String,
    },
    /// `cake stand <repo> <branch> <old> <new>`: one leased fast-forward of a pull request's branch
    /// that `cake stand --merge` stood, from `old` (what origin holds) to `new` (the merge), both
    /// full commit ids. Bobby's own signature only (`STAND_SIGNER`); the `senders` list does not
    /// apply to it.
    Stand {
        repo: String,
        branch: String,
        old: String,
        new: String,
    },
    /// `cake stand-push <repo> <wip branch> <lease> <tip>`: one leased move, over GitHub's API, of a
    /// wip that was flattened, from `lease` (what origin holds) to `tip`: one unsigned commit whose parent is
    /// origin's default branch and whose tree is `lease`'s, so the push changes no content. Bobby's
    /// own signature only (`STAND_SIGNER`), like a stand order.
    StandPush {
        repo: String,
        branch: String,
        lease: String,
        tip: String,
    },
    /// `cake stand-push <repo> <wip branch> <lease> <tip> merges <default> <its head> was ...`:
    /// one leased fast-forward of a wip the default branch was merged into, from `lease` to `tip`.
    /// The content changes, so the text says by how much (`shown`) and is refused when that is no
    /// longer so. Bobby's own signature only (`STAND_SIGNER`), like a stand order.
    StandPushMerge {
        repo: String,
        branch: String,
        lease: String,
        tip: String,
        shown: stand_merge::Shown,
    },
    /// `up-to-main <name>...`: start the deploy pipeline for these cakes and follow them on the
    /// conversation (`up_to_main`). Not a repository's order: no target is looked up, and the
    /// `senders` list gates it like a serve.
    UpToMain { names: Vec<String> },
}

impl Order {
    pub fn repo(&self) -> &str {
        match self {
            Order::Slice { repo, .. }
            | Order::Plan { repo, .. }
            | Order::Stand { repo, .. }
            | Order::StandPush { repo, .. }
            | Order::StandPushMerge { repo, .. } => repo,
            Order::UpToMain { .. } => "",
        }
    }

    /// The wip commit the order names, if it names one.
    pub fn wip(&self) -> Option<&str> {
        match self {
            Order::Slice { wip, .. } | Order::Plan { wip, .. } => wip.as_deref(),
            Order::Stand { .. }
            | Order::StandPush { .. }
            | Order::StandPushMerge { .. }
            | Order::UpToMain { .. } => None,
        }
    }

    /// An order that moves a branch by Bobby's own signature alone (`STAND_SIGNER`), and the
    /// branch it moves: a stand or a stand-push, in either form.
    pub fn bobbys_own(&self) -> Option<&str> {
        match self {
            Order::Stand { branch, .. }
            | Order::StandPush { branch, .. }
            | Order::StandPushMerge { branch, .. } => Some(branch),
            _ => None,
        }
    }
}

/// The one sender whose order pushes a stood branch (`Order::Stand`). The `senders` list widens
/// who may serve, because a served pull request is only opened; a stand order moves a branch, in
/// repositories whose push policy requires Bobby's signature too (Empathic, by the compiled
/// `policy/push.toml`), so it is his alone.
pub const STAND_SIGNER: &str = "bobby";

/// What to send back for a text that is not an order.
const NOT_AN_ORDER: &str = "not an order: send exactly `cake serve <owner/repo> <slice> [wip <commit>] plan <sha256>`, `cake serve <owner/repo> all <N> slices [wip <commit>] plan <sha256>`, `cake stand <owner/repo> <branch> <old commit> <new commit>`, `cake stand-push <owner/repo> <wip branch> <lease commit> <tip commit>` (for a wip main was merged into, the longer line `cake signed-orders --stand-push --merge` prints) or `up-to-main <name>...`; nothing was sent";

/// 40 lowercase hex digits: a full sha1 commit id, as a stand order names it.
fn is_commit40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A branch name a stand order may name: plain, no refspec or option, not `HEAD`, not a ref path,
/// and not a wip (a wip has its own push and its own rules).
fn is_stand_branch(s: &str) -> bool {
    !s.is_empty()
        && s != "HEAD"
        && !s.starts_with(['-', '+', '/', '.'])
        && !s.starts_with("refs/")
        && !s.starts_with("wip/")
        && !s.ends_with(['/', '.'])
        && !s.contains("..")
        && !s.contains("//")
        && !s.contains("@{")
        && !s.ends_with(".lock")
        && s.chars().all(|c| {
            !c.is_control() && !c.is_whitespace() && !matches!(c, ':' | '~' | '^' | '?' | '*' | '[' | '\\')
        })
}

fn is_repo(s: &str) -> bool {
    s.split('/').count() == 2
}

#[path = "signed_queue.rs"]
pub mod queue;

/// 64 lowercase hex digits.
fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A decimal count of at least 1 with no leading zero (so `0`, `02` and `+2` are not counts).
fn count(s: &str) -> Option<usize> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The order in `text`, or `None` when it is not exactly `cake serve <repo> <slice> plan <sha256>`
/// or `cake serve <repo> all <N> slices plan <sha256>`, either with `wip <commit>` before `plan`.
/// The forms are told apart by their words in fixed places (`plan` second to last, `wip` and
/// `slices` before it), so a slice named `all` is still a slice order. A stand order,
/// `cake stand <repo> <branch> <old> <new>`, has no `plan` and is matched first.
pub fn parse(text: &str) -> Option<Order> {
    let w: Vec<&str> = text.split_whitespace().collect();
    if let ["up-to-main", names @ ..] = w.as_slice() {
        return (!names.is_empty()
            && names.len() <= up_to_main::MAX_NAMES
            && names.iter().all(|n| up_to_main::is_name(n)))
        .then(|| Order::UpToMain {
            names: names.iter().map(|n| n.to_string()).collect(),
        });
    }
    if let ["cake", "stand", repo, branch, old, new] = w.as_slice() {
        return (is_repo(repo)
            && is_stand_branch(branch)
            && is_commit40(old)
            && is_commit40(new)
            && old != new)
            .then(|| Order::Stand {
                repo: repo.to_string(),
                branch: branch.to_string(),
                old: old.to_string(),
                new: new.to_string(),
            });
    }
    if let ["cake", "stand-push", repo, branch, lease, tip] = w.as_slice() {
        return (is_repo(repo)
            && branch
                .strip_prefix("wip/")
                .is_some_and(|b| is_stand_branch(b) && !b.starts_with("wip/"))
            && is_commit40(lease)
            && is_commit40(tip)
            && lease != tip)
            .then(|| Order::StandPush {
                repo: repo.to_string(),
                branch: branch.to_string(),
                lease: lease.to_string(),
                tip: tip.to_string(),
            });
    }
    // more words than those six: the merge form, byte for byte, or no order
    if let ["cake", "stand-push", ..] = w.as_slice() {
        return stand_merge::parse(text);
    }
    let (head, wip) = match w.as_slice() {
        [head @ .., "wip", c, "plan", _] if is_commit40(c) => (head, Some(c.to_string())),
        [head @ .., "plan", _] => (head, None),
        _ => return None,
    };
    let sha = w.last().filter(|s| is_sha256(s))?.to_string();
    match head {
        ["cake", "serve", repo, slice] if is_repo(repo) => Some(Order::Slice {
            repo: repo.to_string(),
            slice: slice.to_string(),
            wip,
            plan_sha256: sha,
        }),
        ["cake", "serve", repo, "all", n, "slices"] if is_repo(repo) => {
            count(n).map(|slices| Order::Plan {
                repo: repo.to_string(),
                slices,
                wip,
                plan_sha256: sha,
            })
        }
        _ => None,
    }
}

/// A command that ran and failed: `what` is its command line, `why` what it printed. Shown as
/// `<what>: <why>`; a plan order's reply puts `why` first (`reason_first`), since a reply is cut.
#[derive(Debug)]
struct Failed {
    what: String,
    why: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.what, self.why)
    }
}

impl std::error::Error for Failed {}

/// Why `e` happened, before the command line it came from when it is a failed command.
fn reason_first(e: &anyhow::Error) -> String {
    match e.downcast_ref::<Failed>() {
        Some(f) => format!("{} (from `{}`)", f.why, f.what),
        None => format!("{e:#}"),
    }
}

fn run(dir: &Path, prog: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(prog)
        .current_dir(dir)
        .args(args)
        .output()
        .with_context(|| format!("run {prog}"))?;
    if !o.status.success() {
        return Err(anyhow::Error::new(Failed {
            what: format!("{prog} {}", args.join(" ")),
            why: format!(
                "{}{}",
                String::from_utf8_lossy(&o.stderr).trim(),
                String::from_utf8_lossy(&o.stdout).trim()
            ),
        }));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The commit the plan's base names in the serving clone: what a slice's commits are made on.
fn plan_base(t: &Target) -> Result<String> {
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let base = cut.meta.base.as_deref().unwrap_or("main");
    Ok(run(
        &t.clone,
        "git",
        &["rev-parse", "--verify", "-q", &format!("{base}^{{commit}}")],
    )
    .with_context(|| format!("the plan's base `{base}` in {}", t.clone.display()))?
    .trim()
    .to_string())
}

/// The plan's base must resolve to a commit in the serving clone: a base such as `gh/main` that
/// exists only in the clone the plan was cut in makes every `serve pr` here fail late, after
/// someone has signed. Checked when orders are listed and again before anything is carried out,
/// with the wip: it must be one commit on that base (`cake_core::wip_on_base`), or nothing is served.
pub fn check_base(t: &Target) -> Result<()> {
    if let Some(why) = &t.unread {
        bail!("{why}");
    }
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let base = cut.meta.base.as_deref().unwrap_or("main");
    let spec = format!("{base}^{{commit}}");
    run(&t.clone, "git", &["rev-parse", "--verify", "-q", &spec]).map_err(|_| {
        anyhow::anyhow!(
            "the plan's base `{base}` does not resolve in the serving clone {}: fetch or create that ref there, or cut the plan on a base that exists there",
            t.clone.display()
        )
    })?;
    // a wip is one commit on its base (bobby, 2026-12-15): any other wip is not served
    cake_core::wip_on_base::check(&t.clone, &t.wip, base, cake_core::wip_on_base::Base::OnOrBelow)
        .context("the wip is not served")?;
    Ok(())
}

/// `slice`'s own request hash, with what those requests do (`effects`), from one dry run:
/// `serve pr --update --github gh --only <slice>`. Reads GitHub (gets only), sends nothing.
fn slice_plan_hash(cake: &str, t: &Target, repo: &str, slice: &str) -> Result<Own> {
    plan_hash(cake, t, repo, Some(slice))
}

/// A dry run's request hash, the `#` lines of what its requests do, and the act each one is.
type Own = (String, Vec<String>, Vec<Act>);

/// The plan hash of the dry run `serve pr --update --github gh [--only <slice>]` in `t`'s clone:
/// one slice's requests with `only`, every request the whole plan would send without it. Reads
/// GitHub (gets only), sends nothing.
fn plan_hash(cake: &str, t: &Target, repo: &str, only: Option<&str>) -> Result<Own> {
    check_base(t)?;
    let shared = t.serve_args(repo);
    let mut a: Vec<&str> = shared.iter().map(String::as_str).collect();
    if let Some(slice) = only {
        a.extend(["--only", slice]);
    }
    a.extend(["--dry-run", "--json"]);
    let v: Value = serde_json::from_str(&run(&t.clone, cake, &a)?)?;
    let (shown, acts) = effect_acts(repo, &v["requests"])?;
    v["plan_sha256"].as_str().map(|sha| (sha.to_string(), shown, acts)).ok_or_else(|| {
        anyhow::anyhow!(
            "{}: the dry run printed no plan sha256",
            only.unwrap_or("the whole plan")
        )
    })
}

/// The whole-plan dry run's request hash, with its stack requests: the ones that take a stack apart
/// and the ones that make or extend one. A request's slice is `None` only for a stack request. Read
/// from one dry run, so the hash covers exactly the requests returned; sends nothing.
fn whole_plan(cake: &str, t: &Target, repo: &str) -> Result<(String, StackRequests)> {
    check_base(t)?;
    let shared = t.serve_args(repo);
    let mut a: Vec<&str> = shared.iter().map(String::as_str).collect();
    a.extend(["--dry-run", "--json"]);
    let v: Value = serde_json::from_str(&run(&t.clone, cake, &a)?)?;
    let sha = v["plan_sha256"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the whole plan: the dry run printed no plan sha256"))?;
    let mut stacks = StackRequests::default();
    for r in v["requests"].as_array().into_iter().flatten() {
        if !r["slice"].is_null() {
            continue;
        }
        let req = cake_gh::Request {
            method: r["method"].as_str().unwrap_or("").to_string(),
            path: r["path"].as_str().unwrap_or("").to_string(),
            body: r["body"].clone(),
            slice: None,
        };
        let at = format!("/repos/{repo}/stacks");
        let rest = req.path.strip_prefix(&at).filter(|_| req.method == "POST");
        match rest {
            Some(p) if p.ends_with("/unstack") => stacks.apart.push(req),
            Some(p) if p.is_empty() || p.ends_with("/add") => stacks.made.push(req),
            _ => bail!(
                "{} {}: a request of no slice that is not a stack request, so there is no plan order",
                req.method,
                req.path
            ),
        }
    }
    // every stack taken apart is shown with its members, and one holding a pull request that no
    // slice of the plan serves is refused: the signature would pull it out of its stack unseen
    let nums = |x: &Value| -> Vec<u64> {
        x.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect()
    };
    for r in &stacks.apart {
        let n: u64 = r
            .path
            .rsplit('/')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let Some(info) = v["stacks_apart"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["stack"].as_u64() == Some(n))
        else {
            bail!("stack #{n} is taken apart but the dry run did not say which pull requests are in it, so there is no plan order");
        };
        let (members, outside) = (nums(&info["members"]), nums(&info["outside"]));
        if !outside.is_empty() {
            let list = |v: &[u64]| v.iter().map(|m| format!("#{m}")).collect::<Vec<_>>().join(", ");
            bail!(
                "stack #{n} ({}) would be taken apart, and {} not in this plan would leave it: no plan order",
                list(&members),
                list(&outside)
            );
        }
        stacks.members.push((n, members));
    }
    Ok((sha.to_string(), stacks))
}

/// A plan order's stack requests, exactly as its whole-plan request hash covers them.
#[derive(Debug, Default)]
pub struct StackRequests {
    /// sent before the first slice: GitHub refuses a base change on a stacked pull request
    pub apart: Vec<cake_gh::Request>,
    /// sent after the last slice, once every pull request has a number
    pub made: Vec<cake_gh::Request>,
    /// each stack taken apart and the pull requests in it, all of them the plan's (see `whole_plan`)
    pub members: Vec<(u64, Vec<u64>)>,
}

impl StackRequests {
    /// What the signature does to stacks, for the signer.
    fn effect(&self) -> String {
        let number = |r: &cake_gh::Request| {
            let mut p = r.path.rsplit('/');
            p.next();
            format!("#{}", p.next().unwrap_or(""))
        };
        let mut does: Vec<String> = self
            .apart
            .iter()
            .map(|r| {
                let n = number(r);
                let held = self
                    .members
                    .iter()
                    .find(|(s, _)| format!("#{s}") == n)
                    .map(|(_, m)| {
                        m.iter().map(|x| format!("#{x}")).collect::<Vec<_>>().join(" ")
                    })
                    .unwrap_or_default();
                format!("takes stack {n} (holding {held}) apart before the first slice")
            })
            .collect();
        for r in &self.made {
            let n = r.body["pull_requests"].as_array().map_or(0, Vec::len);
            does.push(if r.path.ends_with("/add") {
                format!("adds {n} pull requests to stack {} after the last slice", number(r))
            } else {
                format!("makes a stack of {n} pull requests after the last slice")
            });
        }
        if does.is_empty() {
            "changes no stack".into()
        } else {
            does.join(", ")
        }
    }
}

/// The prefixes of the only branch names cake ever pushes as slices: `quality/<slug>` is the
/// fleet's name for a slice derived from a qual (`quality:<slug>`), the others are cake's own.
pub(crate) const SLICE_BRANCH_PREFIXES: [&str; 4] = ["pr/", "stack/", "cake/", "quality/"];

/// Only these branch names are ever pushed. A `quality/` branch is exactly `quality/<slug>`, the
/// slug one lowercase segment (`[a-z0-9][a-z0-9-]*`, at most 100 bytes) as a qual's
/// `quality:<slug>` gives it: nothing nested under it, nothing else that merely starts so.
pub(crate) fn is_slice_branch(branch: &str) -> bool {
    if let Some(slug) = branch.strip_prefix("quality/") {
        return is_quality_slug(slug);
    }
    SLICE_BRANCH_PREFIXES.iter().any(|p| branch.starts_with(p))
}

fn is_quality_slug(slug: &str) -> bool {
    slug.len() <= 100
        && slug.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Why `repo`'s push policy would refuse `branch`, said before anything is baked or pushed.
/// empathic checkouts push through the empathic pre-push hook, which lets only `pr/*` slice
/// branches (and updates of `stack/*` ones already on the remote) through: a `cake/*` or
/// `quality/*` head there is refused by the hook at the push, after the order was signed, with
/// no reply on the order. Refusing it here gives the order a reply that says what to change.
pub(crate) fn refused_head(repo: &str, branch: &str) -> Option<String> {
    if !cake_core::cut::is_empathic(repo)
        || branch.starts_with("pr/")
        || branch.starts_with("stack/")
    {
        return None;
    }
    Some(format!(
        "{repo}: its branch `{branch}` is not pr/*, and the empathic pre-push hook pushes only pr/* slice branches (and stack/* ones already on the remote); give the plan `head_prefix = 'pr/'` or the slice a `head` under pr/ and re-pin the order"
    ))
}

/// One slice of a plan order: everything about it that the order's hash covers. Computed once,
/// before anything is sent, and then held to: nothing here is computed again for the send.
#[derive(Debug)]
pub struct Branch {
    pub slice: String,
    /// the branch `cake bake` names for the slice
    pub branch: String,
    /// the commit `cake bake` makes for it from the pinned wip
    pub commit: String,
    /// the commit origin holds for that branch (`git ls-remote origin`), `None` when it has none
    pub was: Option<String>,
    /// `was` is the signed copy of `commit` (`signed_commits::is_signed_copy`): what serving it
    /// pushes is already there
    pub was_signed: bool,
    /// the slice's own request hash (`slice_plan_hash`): its `--expect-plan` when it is sent
    pub requests_sha256: String,
    /// what those requests do, for the signer (`effects`)
    pub effects: Vec<String>,
    /// the act each of those requests is (`effect_acts`), for a delegation's check
    pub acts: Vec<Act>,
}

/// The wip as a plan order covers it: the target's wip branch, what origin holds for it, and the
/// pinned wip commit. Read once, before anything is sent, and then held to.
#[derive(Debug, Default)]
pub struct WipPush {
    /// the target's `branch`; `None`: the order pushes no wip
    pub branch: Option<String>,
    /// the commit origin holds for it (`git ls-remote origin`), `None` when it has none
    pub was: Option<String>,
    /// the pinned wip: what is pushed
    pub commit: String,
    /// the one URL origin is read from and pushed to (`wip_push::one_url`), when a branch is named
    pub url: Option<String>,
    /// how many commits origin's wip has that the pinned wip lacks: what the force-push drops
    /// from the branch (not hashed: `was` and `commit` fix it)
    pub lost: usize,
    /// the `backup/wip-*` branches in the serving clone that keep origin's commit
    pub kept: Vec<String>,
}

impl WipPush {
    /// Whether carrying out the order pushes the wip: the target names its branch and origin holds
    /// another commit there. A wip origin does not have is not pushed: its first push is its owner's.
    pub fn pushes(&self) -> bool {
        self.branch.is_some() && self.was.is_some() && self.was.as_deref() != Some(&self.commit)
    }
}

/// What one plan order covers: every slice, in plan order, the whole-plan request hash, the wip,
/// and the order's hash over all of it (`plan_order_hash`), which is what is signed.
#[derive(Debug)]
pub struct PlanScope {
    pub branches: Vec<Branch>,
    pub requests_sha256: String,
    pub stacks: StackRequests,
    pub wip: WipPush,
    pub order_sha256: String,
}

/// The first line of a plan order's canonical text: the format's name and version. v2: the plan's
/// stack requests are sent (v1 hashed them and sent none). v3: the wip's line is hashed and the
/// wip may be pushed, so no order signed as v1 or v2 matches.
pub const PLAN_ORDER_FORMAT: &str = "cake plan order v3";

/// The canonical text a plan order's hash is taken over (docs/signing.md): the format line, the
/// whole-plan request hash, the wip's line `wip <branch, or none> <origin's URL, or none>
/// <commit on origin, or none> <pinned wip>`, then one line per slice in plan order,
/// `<slice id> <branch> <commit on origin, or none> <baked commit> <slice request hash>`,
/// every line ending in a newline. No field holds whitespace (`plan_scope` refuses one that does).
pub fn plan_order_text(requests_sha256: &str, wip: &WipPush, branches: &[Branch]) -> String {
    let mut text = format!(
        "{PLAN_ORDER_FORMAT}\n{requests_sha256}\nwip {} {} {} {}\n",
        wip.branch.as_deref().unwrap_or("none"),
        wip.url.as_deref().unwrap_or("none"),
        wip.was.as_deref().unwrap_or("none"),
        wip.commit
    );
    for b in branches {
        text.push_str(&format!(
            "{} {} {} {} {}\n",
            b.slice,
            b.branch,
            b.was.as_deref().unwrap_or("none"),
            b.commit,
            b.requests_sha256
        ));
    }
    text
}

/// The sha256 a plan order names: of `plan_order_text`. The one place it is computed, for
/// `signed-orders --plan-order` and for `signed-serve` alike (both through `plan_scope`).
pub fn plan_order_hash(requests_sha256: &str, wip: &WipPush, branches: &[Branch]) -> String {
    cake_core::pins::sha256(&plan_order_text(requests_sha256, wip, branches))
}

/// The wip as an order for `t` covers it: none named, or a `wip/*` branch, the one URL origin is
/// read from and pushed to, and what origin holds for it now. An origin that cannot be read is an
/// error, never "none". Also an error, so no order: a branch git would not take as a branch name,
/// a remote with a push URL other than its fetch URL (or more than one), a wip branch that is a
/// trunk (GitHub's default for `repo`, the plan's, the clone's origin/HEAD, main, master, trunk),
/// and a push that would drop commits from origin's wip that no `backup/wip-*` branch keeps.
/// Run when the order is listed and again when it is carried out, before anything is sent.
fn wip_of(t: &Target, repo: &str) -> Result<WipPush> {
    // a target whose `wip` is a branch pushes there: an order may name a commit origin's head is
    // not (a cut not pushed yet), and carrying it out puts that commit there first
    let Some(branch) = t.branch.as_ref().or(t.wip_branch.as_ref()) else {
        return Ok(WipPush {
            commit: t.wip.clone(),
            ..Default::default()
        });
    };
    if !branch.starts_with("wip/")
        || !one_word(branch)
        || run(&t.clone, "git", &["check-ref-format", "--branch", branch]).is_err()
    {
        bail!(
            "the target's branch {branch:?} is not a wip branch (wip/*) git takes as a branch name, and only a wip is pushed by an order, so there is no plan order"
        );
    }
    let url = crate::wip_push::one_url(&t.clone, "origin")
        .with_context(|| format!("the wip {branch} gets no plan order"))?;
    if !one_word(&url) {
        bail!("origin's URL {url:?} holds whitespace and cannot be named in an order, so there is no plan order");
    }
    // a wip that is a trunk gets no order, not an order every carry-out refuses
    let default = cake_gh::client::default_branch("gh", repo)?;
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let trunks = cake_core::trunk::trunks(&t.clone, "origin", cut.trunk(), &default)?;
    cake_core::trunk::refuse("the wip an order pushes", branch, &trunks)
        .with_context(|| format!("the wip {branch} gets no plan order"))?;
    let was = remote_head(t, branch).with_context(|| format!("read origin for the wip {branch}"))?;
    let mut w = WipPush {
        branch: Some(branch.clone()),
        was: was.clone(),
        commit: t.wip.clone(),
        url: Some(url),
        ..Default::default()
    };
    let Some(was) = was.filter(|c| *c != t.wip) else {
        return Ok(w);
    };
    // what the force-push drops: origin's commits the pinned wip lacks. Origin's commit is fetched
    // into the object store when the clone lacks it (FETCH_HEAD, no ref), and must be the one read.
    let have = |c: &str| run(&t.clone, "git", &["cat-file", "-e", &format!("{c}^{{commit}}")]).is_ok();
    if !have(&was) {
        run(&t.clone, "git", &["fetch", "-q", "origin", &format!("refs/heads/{branch}")])?;
        let fetched = run(&t.clone, "git", &["rev-parse", "FETCH_HEAD"])?.trim().to_string();
        if fetched != was {
            bail!("origin's {branch} moved while it was read ({was}, then {fetched}), so there is no plan order");
        }
    }
    w.lost = run(
        &t.clone,
        "git",
        &["rev-list", "--count", &format!("{}..{was}", t.wip)],
    )?
    .trim()
    .parse()
    .context("count origin's wip commits the pinned wip lacks")?;
    w.kept = run(
        &t.clone,
        "git",
        &["for-each-ref", "--points-at", &was, "--format=%(refname:short)", "refs/heads/backup/"],
    )?
    .lines()
    .filter(|l| l.starts_with("backup/wip-"))
    .map(String::from)
    .collect();
    // a branch-mode wip is the cut each order names: origin's commits it lacks are kept on
    // `backup/wip-origin-*` in the serving clone by the push itself (`push_wip`), before it is sent
    if w.lost > 0 && w.kept.is_empty() && t.wip_branch.is_none() {
        bail!(
            "origin's {branch} ({was}) has {} commit(s) the pinned wip {} lacks, and no backup/wip-* branch in {} keeps it: the force-push would drop them. Stand the wip over origin's (cake stand --apply keeps origin's commit on a backup), pin it and list again; there is no plan order",
            w.lost,
            t.wip,
            t.clone.display()
        );
    }
    Ok(w)
}

/// The `#` line that shows what the order does with the wip, when the target names its branch.
fn wip_shown(repo: &str, w: &WipPush) -> Option<String> {
    let b = w.branch.as_deref()?;
    Some(comment(&match w.was.as_deref() {
        None => format!(
            "{repo}: the wip {b}: origin has none, so it is not pushed (the first push of a wip is its owner's)"
        ),
        Some(c) if c == w.commit => {
            format!("{repo}: the wip {b}: origin already has {c}, the pinned wip: not pushed")
        }
        Some(c) => format!(
            "{repo}: the wip {b} at {:?}: origin has {c}, pushed as {}: force-pushed first, before any slice, with a lease on {c}, which the serving clone keeps on {}; {}; only bobby's own signature pushes it",
            w.url.as_deref().unwrap_or("none"),
            w.commit,
            wip_backup(c),
            if w.lost == 0 {
                "origin's wip has no commit the pinned wip lacks".to_string()
            } else {
                format!(
                    "origin's wip has {} commit(s) the pinned wip lacks, which the push drops from the branch; {} already keeps them",
                    w.lost,
                    w.kept.join(", ")
                )
            }
        ),
    }))
}

/// The branch the serving clone keeps origin's old wip commit on before an order replaces it.
fn wip_backup(was: &str) -> String {
    format!("backup/wip-origin-{}", &was[..12.min(was.len())])
}

/// Push the wip as the order hashed it, before anything else is sent. An `Err` sends nothing:
/// only bobby's own order pushes a wip; origin's commit is fetched, checked against the hashed
/// one and kept on a backup branch first; the push leases on it and never reaches a trunk.
fn push_wip(t: &Target, w: &WipPush, default: &str, from: &str) -> Result<String> {
    let (Some(branch), Some(was)) = (w.branch.as_deref(), w.was.as_deref()) else {
        bail!("the order pushes no wip");
    };
    if from != "bobby" {
        bail!(
            "the order pushes the wip {branch}, and only bobby's own signature pushes a wip ({from} may order the slices alone); nothing was sent"
        );
    }
    run(
        &t.clone,
        "git",
        &["fetch", "-q", "origin", &format!("refs/heads/{branch}")],
    )?;
    let fetched = run(&t.clone, "git", &["rev-parse", "FETCH_HEAD"])?
        .trim()
        .to_string();
    if fetched != was {
        bail!(
            "origin's {branch} is {fetched}, and the order hashed {was}: it moved after the order was listed; nothing was sent"
        );
    }
    // the push, made (and refused, for a trunk) before the backup is written
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let trunks = cake_core::trunk::trunks(&t.clone, "origin", cut.trunk(), default)?;
    let args = cake_core::trunk::wip_push_args(
        "signed-serve",
        &cake_core::trunk::Push {
            remote: "origin",
            branch,
            lease: was,
            source: &w.commit,
        },
        &trunks,
    )?;
    let backup = keep_backup(&t.clone, was)?;
    run(
        &t.clone,
        "git",
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    Ok(format!(
        "wip: {branch} pushed, {was} -> {} (origin's old commit is kept on {backup} in the serving clone)",
        w.commit
    ))
}

/// One field of the canonical text: not empty, no whitespace.
fn one_word(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_whitespace)
}

/// The commit origin holds for `branch`, asked of origin itself (`git ls-remote origin` in the
/// target's clone: the call the push's lease is read by), or `None` when origin has no such
/// branch. An origin that cannot be read is an error, never "none".
fn remote_head(t: &Target, branch: &str) -> Result<Option<String>> {
    let name = format!("refs/heads/{branch}");
    let out = run(&t.clone, "git", &["ls-remote", "origin", &name])?;
    Ok(out.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        match (w.next(), w.next()) {
            (Some(id), Some(r)) if r == name => Some(id.to_string()),
            _ => None,
        }
    }))
}

/// `slice`'s branch in what `cake bake --json` printed, with what origin holds for it and its own
/// requests: everything an order's hash covers about one slice, for both forms of order.
fn branch_of(t: &Target, slice: &str, baked: &Value, own: Own) -> Result<Branch> {
    let b = baked["branches"]
        .as_array()
        .and_then(|l| l.iter().find(|b| b["slice"] == slice))
        .ok_or_else(|| anyhow::anyhow!("{slice}: bake made no branch"))?;
    let branch = b["branch"].as_str().unwrap_or("").to_string();
    if !is_slice_branch(&branch) {
        bail!(
            "{slice}: its branch `{branch}` is not a slice branch (pr/*, stack/*, cake/*, quality/*) and would not be pushed, so there is no order"
        );
    }
    if let Some(why) = refused_head(&t.repo, &branch) {
        bail!("{slice}: {why}; so there is no order");
    }
    let commit = b["commit"].as_str().unwrap_or("").to_string();
    if !one_word(slice) || !one_word(&branch) || !one_word(&commit) {
        bail!(
            "{slice}: its id, its branch `{branch}` or its baked commit `{commit}` is empty or holds whitespace, so it cannot be named in an order"
        );
    }
    // what origin holds for the branch now: listed for the signer, hashed, and the lease
    let was = remote_head(t, &branch)
        .with_context(|| format!("{slice}: read origin for its branch {branch}"))?;
    let base = plan_base(t)?;
    let was_signed = was
        .as_deref()
        .is_some_and(|w| crate::signed_commits::is_signed_copy(&t.clone, w, &commit, &base));
    let (requests_sha256, effects, acts) = own;
    Ok(Branch {
        slice: slice.into(),
        branch,
        commit,
        was,
        was_signed,
        requests_sha256,
        effects,
        acts,
    })
}

/// The first line of a one-slice order's canonical text. Before it, a one-slice order named the
/// slice's request hash, which covered no commit; no order signed that way matches.
pub const SLICE_ORDER_FORMAT: &str = "cake slice order v1";

/// The sha256 a one-slice order names: of the format line and the slice's line as in a plan order's
/// text (docs/signing.md), so it covers the push as well as the requests.
pub fn slice_order_hash(b: &Branch) -> String {
    cake_core::pins::sha256(&format!(
        "{SLICE_ORDER_FORMAT}\n{} {} {} {} {}\n",
        b.slice,
        b.branch,
        b.was.as_deref().unwrap_or("none"),
        b.commit,
        b.requests_sha256
    ))
}

/// What a one-slice order for `slice` covers, or why there is none. Reads GitHub and origin, bakes
/// dry; sends nothing.
fn slice_scope(cake: &str, t: &Target, repo: &str, slice: &str) -> Result<Branch> {
    let own = slice_plan_hash(cake, t, repo, slice)?;
    let plan = t.plan.to_string_lossy().to_string();
    let a = ["bake", "--plan", &plan, "--wip", &t.wip, "--only", slice, "--json"];
    let baked: Value = serde_json::from_str(&run(&t.clone, cake, &a)?)?;
    branch_of(t, slice, &baked, own)
}

/// What a plan order for `t` covers, or why there is none: the plan's base resolves here, the
/// plan has a slice, every slice can be served on its own (the per-slice dry run `signed-orders`
/// lists it by), and every slice bakes to a branch that may be pushed. Reads GitHub (gets only),
/// reads origin (`git ls-remote`) and bakes dry (commits in the object store, no branch written);
/// for a named wip that origin holds another commit for, fetches that commit when the clone
/// lacks it (objects and FETCH_HEAD, no branch) to count what the push would drop; sends nothing.
/// A target with a box has already been read into the serving clone by `signed_plan::pin` before
/// this runs, which writes `refs/cake/box/<branch>`, `FETCH_HEAD` and the box's objects there when
/// the clone lacked the pinned wip.
pub fn plan_scope(cake: &str, t: &Target, repo: &str) -> Result<PlanScope> {
    check_base(t)?;
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    if cut.slices.is_empty() {
        bail!("the plan has no slices, so there is no plan order");
    }
    // every slice's own request hash, kept: it is that slice's `--expect-plan` when it is sent
    let mut own: Vec<Own> = vec![];
    let mut unservable: Vec<String> = vec![];
    for s in &cut.slices {
        match slice_plan_hash(cake, t, repo, &s.id) {
            Ok(h) => own.push(h),
            Err(e) => unservable.push(format!("{}: {e:#}", s.id)),
        }
    }
    if !unservable.is_empty() {
        bail!(
            "{} of {} slices cannot be served, so there is no plan order: {}",
            unservable.len(),
            cut.slices.len(),
            unservable.join("; ")
        );
    }
    let plan = t.plan.to_string_lossy().to_string();
    let baked: Value = serde_json::from_str(&run(
        &t.clone,
        cake,
        &[
            "bake",
            "--plan",
            plan.as_str(),
            "--wip",
            t.wip.as_str(),
            "--json",
        ],
    )?)?;
    let mut branches: Vec<Branch> = vec![];
    for (s, own) in cut.slices.iter().zip(own) {
        branches.push(branch_of(t, &s.id, &baked, own)?);
    }
    let (requests_sha256, stacks) = whole_plan(cake, t, repo)?;
    let wip = wip_of(t, repo)?;
    let order_sha256 = plan_order_hash(&requests_sha256, &wip, &branches);
    Ok(PlanScope {
        branches,
        requests_sha256,
        stacks,
        wip,
        order_sha256,
    })
}

/// What carrying out a slice's requests does to its pull request, one line each: every person asked
/// or removed, label, flip and changed field. A request with no line here is an error, so an order
/// never sends what its listing did not show.
fn effects(repo: &str, requests: &Value) -> Result<Vec<String>> {
    effect_acts(repo, requests).map(|(lines, _)| lines)
}

/// [`effects`], with the act each request is (`cake_sign::delegation::Act`): one matcher sorts a
/// request into both, so what a delegation checks is what the signer's `#` lines show. The acts
/// have one entry per request (none for "changes nothing").
fn effect_acts(repo: &str, requests: &Value) -> Result<(Vec<String>, Vec<Act>)> {
    let at = format!("/repos/{repo}/");
    let mut out: Vec<String> = vec![];
    let mut acts: Vec<Act> = vec![];
    for r in requests.as_array().into_iter().flatten() {
        let (method, path) = (
            r["method"].as_str().unwrap_or(""),
            r["path"].as_str().unwrap_or(""),
        );
        let unknown = || {
            anyhow::anyhow!("{method} {path}: a request with no effect line, so there is no order")
        };
        let body = r["body"].as_object();
        // the names in the body's one field: any other field is not shown, so it is refused
        let names = |key: &str| -> Result<String> {
            let names: Vec<&str> = body
                .filter(|b| b.len() == 1)
                .and_then(|b| b.get(key)?.as_array())
                .and_then(|l| l.iter().map(Value::as_str).collect())
                .ok_or_else(unknown)?;
            Ok(names.join(", "))
        };
        let rest = path.strip_prefix(&at).unwrap_or(path);
        // `pulls/7`, `issues/{pr:pr/1}/labels`: a slice id may hold a `/`
        let of = |prefix: &str, suffix: &str| -> Option<String> {
            let n = rest.strip_prefix(prefix)?.strip_suffix(suffix)?;
            match n.parse::<u64>() {
                Ok(n) => Some(format!("#{n}")),
                Err(_) if n.starts_with("{pr:") && n.ends_with('}') => {
                    Some("the new pull request".into())
                }
                Err(_) => None,
            }
        };
        let (act, line) = match method {
            "POST" if rest == "pulls" => {
                let b = body.ok_or_else(unknown)?;
                let known = ["title", "head", "base", "body"];
                if b.keys().any(|k| !known.contains(&k.as_str())) {
                    return Err(unknown());
                }
                (
                    Act::OpenPrs,
                    format!(
                        "opens a new pull request ready for review, base {}, title {}",
                        r["body"]["base"], r["body"]["title"]
                    ),
                )
            }
            "POST" if path == "/graphql" => {
                let q = r["body"]["query"].as_str().unwrap_or("");
                if q.contains("markPullRequestReadyForReview") {
                    (Act::MarkReady, "makes its pull request ready for review".to_string())
                } else {
                    return Err(unknown());
                }
            }
            "PATCH" => {
                let pr = of("pulls/", "").ok_or_else(unknown)?;
                let mut does: Vec<String> = vec![];
                for (k, v) in body.ok_or_else(unknown)? {
                    does.push(match k.as_str() {
                        "title" | "base" => format!("{k} becomes {v}"),
                        "body" => "body text changes".into(),
                        _ => return Err(unknown()),
                    });
                }
                (Act::EditPrs, format!("{pr}: {}", does.join(", ")))
            }
            _ => {
                let asked = of("pulls/", "/requested_reviewers");
                let assigned = of("issues/", "/assignees");
                let labels = of("issues/", "/labels");
                match (method, asked, assigned, labels) {
                    ("POST", Some(pr), _, _) => (
                        Act::Reviewers,
                        format!("{pr}: asks for review: {}", names("reviewers")?),
                    ),
                    ("DELETE", Some(pr), _, _) => (
                        Act::Reviewers,
                        format!("{pr}: removes review requests: {}", names("reviewers")?),
                    ),
                    ("POST", _, Some(pr), _) => (
                        Act::Assignees,
                        format!("{pr}: assigns: {}", names("assignees")?),
                    ),
                    ("DELETE", _, Some(pr), _) => (
                        Act::Assignees,
                        format!("{pr}: unassigns: {}", names("assignees")?),
                    ),
                    ("PUT", _, _, Some(pr)) => (
                        Act::Labels,
                        format!("{pr}: labels become exactly: {}", names("labels")?),
                    ),
                    ("DELETE", _, _, Some(pr)) => {
                        (Act::Labels, format!("{pr}: removes every label"))
                    }
                    _ => return Err(unknown()),
                }
            }
        };
        out.push(line);
        acts.push(act);
    }
    if out.is_empty() {
        out.push("changes nothing on its pull request".into());
    }
    Ok((out, acts))
}

/// What pushing a baked branch does to origin, from what origin itself answered (`remote_head`):
/// the same value the order's hash covers and the push's lease expects.
enum Push {
    New,
    Unchanged,
    Replaced,
}

fn push_of(b: &Branch) -> Push {
    match b.was.as_deref() {
        None => Push::New,
        Some(c) if c == b.commit || b.was_signed => Push::Unchanged,
        Some(_) => Push::Replaced,
    }
}

/// Every act a one-slice order does: its requests' acts, and pushing its branch unless origin
/// already holds the baked commit. Sorted, each once.
pub fn slice_acts(b: &Branch) -> Vec<Act> {
    let mut a = b.acts.clone();
    if !matches!(push_of(b), Push::Unchanged) {
        a.push(Act::PushSlices);
    }
    a.sort();
    a.dedup();
    a
}

/// Every act a plan order does: each slice's ([`slice_acts`]), the stack requests, and pushing
/// the wip when it would. Sorted, each once.
pub fn plan_acts(s: &PlanScope) -> Vec<Act> {
    let mut a: Vec<Act> = s.branches.iter().flat_map(slice_acts).collect();
    if !s.stacks.apart.is_empty() || !s.stacks.made.is_empty() {
        a.push(Act::Stacks);
    }
    if s.wip.pushes() {
        a.push(Act::PushWip);
    }
    a.sort();
    a.dedup();
    a
}

/// One line of a `#` comment: never an order, whatever the text holds. Every control character
/// and every whitespace other than a space (newlines, U+0085, U+2028, U+2029, ESC, tabs) becomes
/// a space, so nothing a reader or a terminal shows can start another line.
fn comment(text: &str) -> String {
    let one: String = text
        .chars()
        .map(|c| if c != ' ' && (c.is_control() || c.is_whitespace()) { ' ' } else { c })
        .collect();
    format!("# {one}")
}

/// The `#` lines that show one slice's push and everything its requests do, before it is signed.
fn shown(repo: &str, b: &Branch) -> Vec<String> {
    let state = match push_of(b) {
        Push::New => "created",
        Push::Unchanged => "unchanged",
        Push::Replaced => "force-pushed, replacing what origin has",
    };
    let mut lines = vec![comment(&format!(
        "{repo} {}: branch {}, origin has {}, pushed as {}: {state}",
        b.slice,
        b.branch,
        b.was.as_deref().unwrap_or("none"),
        b.commit
    ))];
    for e in &b.effects {
        lines.push(comment(&format!("{repo} {}: {e}", b.slice)));
    }
    lines
}

/// `signed-orders --plan-order`: for every target (or `only_repo`), the one line that orders the
/// whole plan, after `#` lines listing what that signature causes: each slice's branch, the
/// commit origin holds for it now (or `none`) and the commit it is pushed as, with what it does to
/// the slice's pull request (every person, label, flip and field), then what the
/// signature can and cannot do and what voids it, then the whole-plan request hash. A plan with
/// any slice that cannot be served, or an origin that cannot be read, gets a `#` line saying why
/// and no order, and the `bool` is false.
pub fn plan_orders(
    cake: &str,
    targets: &Targets,
    only_repo: Option<&str>,
) -> Result<(Vec<String>, bool)> {
    let mut lines = vec![];
    let mut all = true;
    for t in targets
        .targets
        .iter()
        .filter(|t| only_repo.is_none_or(|r| t.repo == r))
    {
        let scope = match plan_scope(cake, t, &t.repo) {
            Ok(scope) => scope,
            Err(e) => {
                lines.push(comment(&format!("{}: {e:#}", t.repo)));
                all = false;
                continue;
            }
        };
        let n = scope.branches.len();
        lines.push(comment(&format!(
            "{}: one signature serves all {n} slices of {} from wip {}, in this order (origin was read just now, by git ls-remote in {}):",
            t.repo,
            t.source,
            t.wip_shown(),
            t.clone.display()
        )));
        lines.extend(wip_shown(&t.repo, &scope.wip));
        let (mut new, mut unchanged, mut replaced) = (0usize, 0usize, 0usize);
        for b in &scope.branches {
            match push_of(b) {
                Push::New => new += 1,
                Push::Unchanged => unchanged += 1,
                Push::Replaced => replaced += 1,
            }
            lines.extend(shown(&t.repo, b));
        }
        lines.push(comment(&format!(
            "{}: this one signature force-pushes {n} branches to origin of {} ({new} created, {unchanged} unchanged, {replaced} replaced){} and, for each of the {n} slices, may create its pull request or change that pull request's title, body and base, mark it ready for review, and add or remove its reviewers, assignees and labels; it {}; it cannot close, merge or delete a pull request or a branch; it is refused, with nothing sent, if the wip pin, the plan, any commit listed above (on origin or pushed) or any request has changed when it is carried out",
            t.repo,
            t.clone.display(),
            match (scope.wip.pushes(), scope.wip.branch.as_deref()) {
                (true, Some(b)) => format!(", and before them the wip {b}"),
                _ => String::new(),
            },
            scope.stacks.effect()
        )));
        lines.extend(each::lines(&t.repo, &scope));
        lines.push(comment(&format!(
            "{}: the sha256 below is of the text `{PLAN_ORDER_FORMAT}`, the whole-plan request hash {}, the wip's line, and one line per slice (docs/signing.md)",
            t.repo, scope.requests_sha256
        )));
        lines.push(format!(
            "cake serve {} all {n} slices{} plan {}",
            t.repo,
            t.order_wip(),
            scope.order_sha256
        ));
    }
    Ok((lines, all))
}

/// The lines to queue for Bobby's signature, one per slice of every target (or of `only_repo`):
/// exactly what `signed-serve` will accept, hash included. A slice that cannot be served (no
/// changes, a plan base that does not resolve here, ...) is a `# ` comment line saying why, and
/// the `bool` is false: do not queue what is not listed.
pub fn orders(
    cake: &str,
    targets: &Targets,
    only_repo: Option<&str>,
    only_slice: Option<&str>,
) -> Result<(Vec<String>, bool)> {
    let mut lines = vec![];
    let mut all = true;
    for t in targets
        .targets
        .iter()
        .filter(|t| only_repo.is_none_or(|r| t.repo == r))
    {
        if let Err(e) = check_base(t) {
            lines.push(comment(&format!("{}: {e:#}", t.repo)));
            all = false;
            continue;
        }
        let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
            .with_context(|| format!("read plan {}", t.plan.display()))?;
        for s in cut
            .slices
            .iter()
            .filter(|s| only_slice.is_none_or(|x| s.id == x))
        {
            match slice_scope(cake, t, &t.repo, &s.id) {
                Ok(b) => {
                    lines.extend(shown(&t.repo, &b));
                    let h = slice_order_hash(&b);
                    lines.push(format!("cake serve {} {}{} plan {h}", t.repo, s.id, t.order_wip()));
                }
                Err(e) => {
                    lines.push(comment(&format!("{} {}: {e:#}", t.repo, s.id)));
                    all = false;
                }
            }
        }
    }
    Ok((lines, all))
}

/// Carry out a one-slice order; the reply text (a PR link, or why nothing was sent).
fn carry_out_slice(
    cake: &str,
    t: &Target,
    repo: &str,
    slice: &str,
    signed: &str,
) -> Result<String> {
    // is it still what was shown and approved? Compute the hash here (a dry run and a dry bake: read
    // GitHub and origin, send nothing) so a refusal can say which hash was computed and which was
    // signed. Everything it covers is kept in `b` and held to below.
    let b = slice_scope(cake, t, repo, slice)?;
    let computed = slice_order_hash(&b);
    if computed != signed {
        bail!(
            "the plan changed since it was approved, or the signed hash is not this slice's: signed {signed}, signed-serve computed {computed} for {repo} {slice}; nothing was sent (`cake signed-orders` prints the lines to sign)"
        );
    }
    let mut pushed = false;
    // the trunk as GitHub names it now, read before anything is sent: unread, nothing is
    let default = cake_gh::client::default_branch("gh", repo)?;
    let prs = match send_slice(cake, t, repo, &b, &default, &mut pushed) {
        Ok(prs) => prs,
        // not an `Err`: that reads as "nothing was sent"
        Err(e) if pushed => {
            return Ok(format!(
                "{slice}: failed: {}; its branch {} was already pushed (origin now has {}) and its pull request was not confirmed",
                reason_first(&e).chars().take(300).collect::<String>(),
                b.branch,
                b.commit
            ));
        }
        Err(e) => return Err(e),
    };
    Ok(if prs.is_empty() {
        format!("{slice}: served; GitHub already matched the plan (plan sha256 {computed})")
    } else {
        format!(
            "{slice}: served {} (plan sha256 {computed})",
            prs.join(" ")
        )
    })
}

/// Carry out a whole-plan order; the reply lines. An `Err` is a refusal before anything was
/// sent. Once sending starts, the lines say which slices were served, with their PR links, and
/// which were not: the first slice that fails stops the rest.
fn carry_out_plan(
    cake: &str,
    t: &Target,
    repo: &str,
    slices: usize,
    signed: &str,
    from: &str,
) -> Result<Vec<String>> {
    // 1. is it the approved plan, all of it? The count and the order's hash are computed here
    // (dry runs, a dry bake and ls-remote: read GitHub and origin, send nothing) so a refusal
    // can say both sides. Everything the hash covers is kept in `scope` for step 2.
    let scope = plan_scope(cake, t, repo)?;
    if scope.branches.len() != slices {
        bail!(
            "the order names {slices} slices and the plan has {}: signed {slices}, signed-serve counted {} for {repo}; nothing was sent (`cake signed-orders --plan-order` prints the line to sign)",
            scope.branches.len(),
            scope.branches.len()
        );
    }
    if scope.order_sha256 != signed {
        bail!(
            "the plan, its baked commits, origin's branches or GitHub changed since it was approved, or the signed hash is not this plan's: signed {signed}, signed-serve computed {} for {repo} all {slices} slices; nothing was sent (`cake signed-orders --plan-order` prints the line to sign)",
            scope.order_sha256
        );
    }
    // 2. every slice in plan order, each by the one-slice steps, held to what was hashed in
    // step 1: the kept request hash is its `--expect-plan` (never one computed again here), the
    // kept commit is what must bake now and what is pushed, the kept origin commit is the lease
    // the trunk as GitHub names it now, read once BEFORE any stack is taken apart: a failed read
    // is an `Err` (nothing was sent), never a stack left apart with nothing pushed
    let default = cake_gh::client::default_branch("gh", repo)?;
    // the wip first, before any stack comes apart or any slice is pushed: an `Err` here is a
    // refusal with nothing sent (not bobby's own order, origin moved, a trunk)
    let wip: Vec<String> = if scope.wip.pushes() {
        vec![push_wip(t, &scope.wip, &default, from)?]
    } else {
        vec![]
    };
    let mut served: Vec<String> = vec![];
    let mut failed: Option<String> = None;
    let mut numbers: Vec<(String, u64)> = vec![];
    // the kept stack requests, never ones computed again: apart first, made once every slice is served
    for (i, r) in scope.stacks.apart.iter().enumerate() {
        if let Err(e) = cake_gh::client::run_plan("gh", std::slice::from_ref(r)) {
            let why: String = reason_first(&e).chars().take(300).collect();
            // not an `Err`: that reads as "nothing was sent"
            let mut lines = vec![format!(
                "{repo}: stopped: 0 of {slices} slices served (plan sha256 {signed}): a stack did not come apart ({i} of {} did before it): {why}; no slice branch was pushed and no pull request was changed",
                scope.stacks.apart.len()
            )];
            lines.extend(wip);
            return Ok(lines);
        }
    }
    for b in &scope.branches {
        let mut pushed = false;
        match send_slice(cake, t, repo, b, &default, &mut pushed) {
            Ok(prs) if prs.is_empty() => served.push(format!(
                "{}: served; GitHub already matched the plan",
                b.slice
            )),
            Ok(prs) => {
                let n = prs.last().and_then(|l| l.rsplit('/').next()?.parse().ok());
                numbers.extend(n.map(|n| (b.slice.clone(), n)));
                served.push(format!("{}: served {}", b.slice, prs.join(" ")));
            }
            Err(e) => {
                // the reason first: a reply is cut, and a failed command's line is long
                let why: String = reason_first(&e).chars().take(300).collect();
                let branch = if pushed {
                    format!(
                        "its branch {} was already pushed (origin now has {}) and its pull request was not confirmed",
                        b.branch, b.commit
                    )
                } else {
                    format!("its branch {} was not pushed", b.branch)
                };
                failed = Some(format!(
                    "{}: failed: {why}; {branch}; the slices after it were not tried",
                    b.slice
                ));
                break;
            }
        }
    }
    let done = served.len();
    let mut lines = vec![match &failed {
        None => format!("{repo}: all {slices} slices served (plan sha256 {signed})"),
        Some(_) => format!(
            "{repo}: stopped: {done} of {slices} slices served (plan sha256 {signed})"
        ),
    }];
    lines.extend(wip);
    lines.extend(served);
    if let Some(f) = failed {
        lines.push(f);
        let rest: Vec<&str> = scope
            .branches
            .iter()
            .skip(done + 1)
            .map(|b| b.slice.as_str())
            .collect();
        if !rest.is_empty() {
            lines.push(format!("not sent: {}", rest.join(", ")));
        }
        if !scope.stacks.apart.is_empty() {
            lines.push("stack: taken apart and not made again; a new order makes it".into());
        }
        return Ok(lines);
    }
    for r in &scope.stacks.made {
        let mut r = r.clone();
        let sent = cake_gh::substitute(&mut r.body, &numbers)
            .and_then(|()| cake_gh::client::run_plan("gh", std::slice::from_ref(&r)));
        lines.push(match sent {
            Ok(_) => "stack: made".into(),
            Err(e) => {
                let why: String = reason_first(&e).chars().take(300).collect();
                format!("stack: failed: {why}; every slice above was served; a new order makes it")
            }
        });
    }
    Ok(lines)
}

/// Carry out a stand order (`cake stand <repo> <branch> <old> <new>`, docs/signing.md "Pushing a
/// stood pull request branch in Empathic") in `t`'s clone; the reply. Every check is made before
/// anything is sent, and an `Err` is a refusal with nothing sent:
/// 1. the branch is no trunk (main, master, trunk, the target plan's trunk, GitHub's default
///    branch read now, the clone's record of origin's; a plan that cannot be read is a refusal);
///    origin has one URL, and a URL that mentions GitHub names `repo` (one
///    that mentions GitHub but cannot be read as a repository is refused); GitHub, asked for
///    `repo` now, answers with `repo` itself (`full_name`, case aside), not a renamed or
///    transferred one;
/// 2. origin holds exactly `old` (`git ls-remote`, not the clone's last fetch);
/// 3. both commits are in the clone (each fetched from origin by its id when it is not, and held
///    to exactly that id), and `old` is an ancestor of `new`;
/// 4. and 5. [`crate::stood::check_merge_stand`]: `new` is a merge of exactly two parents, the
///    first `old`; the second is an ancestor of origin's default-branch tip, read now; and
///    `cake stand --merge`'s plan of `old` on it makes exactly `new`'s tree.
///
/// Then one push of `new` to `branch`, leased on `old`, built by
/// [`cake_core::trunk::stood_push_args`], and origin read back.
fn carry_out_stand(t: &Target, repo: &str, branch: &str, old: &str, new: &str) -> Result<String> {
    let clone = &t.clone;
    // 1. no trunk, by name first; the target plan's own trunk next (as a slice order's push has
    // it), then GitHub's default and the clone's record below, before anything else is read
    cake_core::trunk::refuse("signed-serve stand", branch, &[] as &[&str])?;
    if branch.starts_with("wip/") {
        bail!("{branch} is a wip: a stand order pushes only a pull request's branch; nothing was sent");
    }
    if let Some(why) = &t.unread {
        bail!(
            "the target's plan cannot be read ({why}), so its trunk cannot be ruled out; nothing was sent"
        );
    }
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    let plan_trunk = cut.trunk().to_string();
    cake_core::trunk::refuse("signed-serve stand", branch, &[plan_trunk.as_str()])?;
    let default = origin_is(t, repo)?;
    // every trunk (main, master, trunk, GitHub's default, the plan's, the clone's record of
    // origin's), refused here, before origin is read, and held again by the push's arguments
    let trunks = cake_core::trunk::trunks(clone, "origin", &plan_trunk, &default)?;
    cake_core::trunk::refuse("signed-serve stand", branch, &trunks)?;
    // 2. origin holds exactly old, asked of origin itself
    let now = remote_head(t, branch)?;
    if now.as_deref() != Some(old) {
        bail!(
            "origin holds {} for {branch}, not the signed old commit {old}: it moved since the order was made; nothing was sent",
            now.as_deref().unwrap_or("no branch")
        );
    }
    // 3. both commits here (fetched from origin by the signed id when they are not, and held to
    // exactly it), and new descends from old
    for c in [new, old] {
        have_commit(clone, c)?;
    }
    if !cake_core::tree::is_ancestor(clone, old, new) {
        bail!("{old} is not an ancestor of {new}: the push would not be a fast-forward; nothing was sent");
    }
    // 4. and 5. new is the merge stand of old on the trunk, and nothing else
    let refs = crate::remote_refs::RemoteRefs::new("origin", "gh", |args| run(clone, "git", args));
    crate::stood::check_merge_stand(clone, &refs, &default, branch, old, new)?;
    let push = cake_core::trunk::stood_push_args(
        "signed-serve stand",
        &cake_core::trunk::Push {
            remote: "origin",
            branch,
            lease: old,
            source: new,
        },
        &trunks,
    )?;
    run(clone, "git", &push.iter().map(String::as_str).collect::<Vec<_>>())?;
    // git accepted it, so it was made: the read-back only adds a warning
    Ok(match remote_head(t, branch) {
        Ok(Some(c)) if c == new => format!("{repo} {branch}: pushed {old} -> {new} (a fast-forward)"),
        Ok(after) => format!(
            "{repo} {branch}: pushed {old} -> {new}; warning: origin now holds {} for it, something moved it since",
            after.as_deref().unwrap_or("no branch")
        ),
        Err(e) => format!(
            "{repo} {branch}: pushed {old} -> {new}; warning: origin could not be read back to confirm it ({})",
            reason_first(&e).chars().take(200).collect::<String>()
        ),
    })
}

/// That the target's clone pushes to `repo` and GitHub still calls it `repo`; its default branch.
/// Refused, nothing sent, when origin's URL names another repository (or one cake cannot read),
/// or GitHub answers with another name (renamed or transferred) or none.
fn origin_is(t: &Target, repo: &str) -> Result<String> {
    let clone = &t.clone;
    let url = crate::wip_push::one_url(clone, "origin")?;
    match crate::wip_push::github_name(&url) {
        Some(n) if !n.eq_ignore_ascii_case(repo) => bail!(
            "origin of {} pushes to {n} on GitHub, not to {repo}; nothing was sent",
            clone.display()
        ),
        None if url.to_ascii_lowercase().contains("github") => bail!(
            "origin of {} is {url:?}, which mentions GitHub but names no repository cake can read, so it cannot be checked against {repo}; nothing was sent",
            clone.display()
        ),
        _ => {}
    }
    // the repository as GitHub names it now (through gh, as every order), and its trunk: unread,
    // or another repository, and nothing is sent (asked by the target's own spelling of the name,
    // which the order's matched case aside)
    let github = cake_gh::client::repository("gh", &t.repo)?;
    match github.full_name.as_deref() {
        Some(full) if full.eq_ignore_ascii_case(repo) => {}
        Some(full) => bail!(
            "GitHub answers {repo} with {full}: the repository was renamed or transferred, and the order names {repo}; nothing was sent"
        ),
        None => bail!(
            "GitHub did not say which repository {repo} is (no full_name), so a rename or transfer cannot be ruled out; nothing was sent"
        ),
    }
    Ok(github.default_branch)
}

/// That `c` is a commit in `clone`, fetched from origin by that id when it is not, and held to
/// exactly it.
fn have_commit(clone: &Path, c: &str) -> Result<()> {
    let commit = |c: &str| {
        run(clone, "git", &["rev-parse", "-q", "--verify", &format!("{c}^{{commit}}")])
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| s == c)
    };
    if commit(c).is_none() {
        // a fetch only reads; whatever it brings, the commit is then held to exactly `c`
        let _ = run(
            clone,
            "git",
            &["fetch", "-q", "--no-tags", "--no-recurse-submodules", "origin", c],
        );
        if commit(c).is_none() {
            bail!(
                "{c} is not a commit in {}, and origin did not give it by that id: make the stand in this clone (or fetch it here) first; nothing was sent",
                clone.display()
            );
        }
    }
    Ok(())
}

/// Keeps `was` on its backup branch ([`wip_backup`]) in `clone` before a push replaces it on
/// origin; the branch's name. Refused when that branch already holds another commit.
fn keep_backup(clone: &Path, was: &str) -> Result<String> {
    let backup = wip_backup(was);
    let kept = format!("refs/heads/{backup}");
    match run(clone, "git", &["rev-parse", "-q", "--verify", &kept]) {
        Ok(c) if c.trim() == was => {}
        Ok(c) => bail!(
            "{backup} already holds {}, not {was}; nothing was sent",
            c.trim()
        ),
        Err(_) => {
            run(
                clone,
                "git",
                &["update-ref", "-m", "cake signed-serve", &kept, was, &"0".repeat(was.len())],
            )?;
        }
    }
    Ok(backup)
}

/// Carry out bobby's `cake stand-push <repo> <wip branch> <lease> <tip>` (Bobby's one-commit
/// wip) over GitHub's API, in this process: no git and no gh runs (Bobby, 2026-12-15: "cake sure
/// should push the branch, not with git or gh"). The tip's commit object is read from the serving
/// clone in-process (gix), and [`cake_gh::git_data::push_commit`] checks, before it sends
/// anything, that
/// 1. the branch is a wip and not the default branch, and GitHub still calls the repository `repo`;
/// 2. origin holds exactly `lease` for it;
/// 3. `tip` is one commit whose only parent is the default branch's head, read now;
/// 4. `tip`'s tree is `lease`'s: the flatten changed no content;
/// 5. `tip` carries no signature (no `gpgsig` header): the one wip commit is unsigned.
///
/// Then `lease` is kept on `refs/cake/pins/<lease>` on GitHub, the commit is made there (its id
/// must come back as `tip`, unsigned), the branch is moved by `updateRefs` leased on `lease`, and
/// read back. Every request goes through the cake hub (`hub`), which counts it.
fn carry_out_stand_push(
    t: &Target,
    hub: Option<&str>,
    repo: &str,
    branch: &str,
    lease: &str,
    tip: &str,
) -> Result<String> {
    if !branch.starts_with("wip/") {
        bail!("{branch} is not a wip: a stand-push order pushes only a wip/* branch; nothing was sent");
    }
    cake_core::trunk::refuse("signed-serve stand-push", branch, &[] as &[&str])?;
    let hub = match hub {
        Some(h) if h.starts_with("http://127.0.0.1:") || h.starts_with("http://localhost:") => h,
        Some(h) => bail!(
            "the hub {h} is not a loopback address: a stand-push is made through the cake hub (http://127.0.0.1:PORT), never through gh; nothing was sent"
        ),
        None => bail!(
            "cake signed-serve was started without --hub: a stand-push is made over GitHub's API through the cake hub, never by git or gh; nothing was sent"
        ),
    };
    let raw = commit_object(&t.clone, tip)?;
    let parts = cake_gh::git_data::parse_commit(&raw)
        .with_context(|| format!("{tip} in {} could not be read as a commit; nothing was sent", t.clone.display()))?;
    let client = cake_gh::client::Client::ambient(hub);
    let pushed = cake_gh::git_data::push_commit(&client, repo, branch, lease, tip, &parts)?;
    Ok(format!(
        "{repo} {branch}: pushed {lease} -> {tip} over GitHub's API, one commit on the default branch with the same tree ({lease} is kept on {})",
        pushed.kept
    ))
}

/// The raw commit object `c` (a full SHA-1) in `clone`, read in this process (gix): no git runs.
/// Refused when `clone` holds no such commit: the stand is made in the serving clone.
fn commit_object(clone: &Path, c: &str) -> Result<String> {
    let bytes = (c.len() == 40)
        .then(|| {
            (0..20)
                .map(|i| u8::from_str_radix(&c[2 * i..2 * i + 2], 16).ok())
                .collect::<Option<Vec<u8>>>()
        })
        .flatten()
        .filter(|_| c.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .ok_or_else(|| anyhow::anyhow!("{c} is not a full commit id (40 lowercase hex); nothing was sent"))?;
    let repo = gix::open(clone)
        .map_err(|e| anyhow::anyhow!("{} could not be opened as a git repository: {e}; nothing was sent", clone.display()))?;
    let id = gix::ObjectId::from_bytes_or_panic(&bytes);
    let obj = repo.find_object(id).map_err(|e| {
        anyhow::anyhow!(
            "{c} is not an object in {} ({e}): make the stand in this clone first; nothing was sent",
            clone.display()
        )
    })?;
    if obj.kind != gix::object::Kind::Commit {
        bail!("{c} in {} is a {}, not a commit; nothing was sent", clone.display(), obj.kind);
    }
    String::from_utf8(obj.data.clone())
        .map_err(|_| anyhow::anyhow!("{c} in {} is not UTF-8; nothing was sent", clone.display()))
}

/// The one-slice steps: bake the slice's branch from the pinned wip, push it (slice branches
/// only), serve it with `--expect-plan` of its kept request hash. The links of the PRs it made or
/// changed.
///
/// `k` is the slice as its order hashed it. Nothing is pushed unless bake now makes the kept branch
/// at the kept commit; that commit itself is what is pushed, not whatever the local branch holds;
/// and the push's lease expects the kept origin commit (no branch, when there was none), so a branch
/// that moved on origin after the order was listed is refused, not overwritten.
///
/// `pushed` is set once the push has succeeded, so a failure can say which side of it it is on.
fn send_slice(
    cake: &str,
    t: &Target,
    repo: &str,
    k: &Branch,
    default: &str,
    pushed: &mut bool,
) -> Result<Vec<String>> {
    let slice = k.slice.as_str();
    let plan = t.plan.to_string_lossy().to_string();
    let common = |verb: &[&str]| -> Vec<String> {
        verb.iter()
            .map(|s| s.to_string())
            .chain(
                ["--plan", &plan, "--wip", &t.wip, "--only", slice, "--json"]
                    .iter()
                    .map(|s| s.to_string()),
            )
            .collect()
    };
    fn args(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }
    let mut serve = t.serve_args(repo);
    serve.extend(["--only", slice, "--json"].map(String::from));
    // 1. the slice's branch, baked from the pinned wip, pushed (pr/*, stack/*, cake/*, quality/* only)
    // a target's `checks` run on the slice's tree first (bake's gate); a failure bails before
    // --apply writes the branch, so nothing of the slice is pushed
    let mut bake = common(&["bake", "--apply"]);
    if !t.checks.is_empty() {
        bake.extend(["--gate-cmd".to_string(), cake_core::gate::lines(&t.checks)]);
    }
    let baked: Value = serde_json::from_str(&run(&t.clone, cake, &args(&bake))?)?;
    let b = baked["branches"]
        .as_array()
        .and_then(|l| l.iter().find(|b| b["slice"] == slice))
        .ok_or_else(|| anyhow::anyhow!("{slice}: bake made no branch"))?;
    let branch = b["branch"].as_str().unwrap_or("");
    if !is_slice_branch(branch) {
        bail!("{branch}: not a slice branch (pr/*, stack/*, cake/*, quality/*); not pushed");
    }
    if let Some(why) = refused_head(&t.repo, branch) {
        bail!("{why}; not pushed");
    }
    let commit = b["commit"].as_str().unwrap_or("");
    if k.branch != branch || k.commit != commit {
        bail!(
            "bake now makes {branch} at {commit}, and the order was checked for {} at {}: the plan, the wip or the plan's base changed after the order was checked; not pushed",
            k.branch,
            k.commit
        );
    }
    let cut = cake_core::cut::Cut::load(&std::fs::read_to_string(&t.plan)?)
        .with_context(|| format!("read plan {}", t.plan.display()))?;
    // the kept commit, signed now (this is Bobby's order), and every commit it adds on the plan's
    // base verified as signed before anything is pushed: never an unsigned fallback
    let base = plan_base(t)?;
    let signed = crate::signed_commits::sign(&t.clone, &k.commit, &base)?;
    crate::signed_commits::require_signed(&t.clone, &signed, &base)?;
    // what the push expects origin to hold, and what it pushes
    let (lease, source) = (k.was.as_deref().unwrap_or(""), &signed);
    let push = cake_core::trunk::push_args(
        "signed-serve",
        &cake_core::trunk::Push {
            remote: "origin",
            branch,
            lease: &lease,
            source: &source,
        },
        // the trunk as GitHub names it now (through gh, as the serve below): unread, not pushed
        &cake_core::trunk::trunks(
            &t.clone,
            "origin",
            cut.trunk(),
            default,
        )?,
    )?;
    run(
        &t.clone,
        "git",
        &push.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    *pushed = true;
    // 2. serve exactly the plan that was checked
    let mut send = serve;
    send.extend(["--expect-plan", &k.requests_sha256].map(String::from));
    let out: Value = serde_json::from_str(&run(&t.clone, cake, &args(&send))?)?;
    let mut prs: Vec<String> = out["served"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["pr"].as_u64())
        .map(|n| format!("https://github.com/{repo}/pull/{n}"))
        .collect();
    prs.dedup();
    Ok(prs)
}

/// The replies as chitin messages of at most `max` characters each: whole lines are kept
/// together while they fit, and a line longer than `max` is cut to it.
fn pack(lines: &[String], max: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in lines {
        let l: String = l.chars().take(max).collect();
        let fits = out
            .last()
            .is_some_and(|m| m.chars().count() + 1 + l.chars().count() <= max);
        if fits {
            if let Some(m) = out.last_mut() {
                m.push('\n');
                m.push_str(&l);
            }
        } else {
            out.push(l);
        }
    }
    out
}

/// Carry out a serve order (one slice or a whole plan) for its target at the wip the order names
/// (a wip branch's commit is the order's), or an up-to-main order (no target: it starts the deploy
/// pipeline and is followed from `state`, `signed_up_to_main.rs`); the reply lines. Bobby's path,
/// and a delegated order's.
fn serve_order(
    cake: &str,
    targets: &Targets,
    state: &Path,
    id: &str,
    o: &Order,
    from: &str,
    plans: &crate::signed_plan::Plans,
) -> Vec<String> {
    if let Order::UpToMain { names } = o {
        return up_to_main::order(targets.up_to_main.as_ref(), state, id, from, names);
    }
    let Some(t) = targets.targets.iter().find(|t| t.repo == o.repo()) else {
        return vec![format!("{}: not a cake-serve target; nothing was sent", o.repo())];
    };
    match crate::signed_plan::at_order(t, o.wip(), plans) {
        Err(e) => vec![format!("{}: nothing was sent: {e:#}", o.repo())],
        Ok(at) => {
            let t = at.as_ref().unwrap_or(t);
            match o {
                Order::Slice {
                    repo,
                    slice,
                    plan_sha256,
                    ..
                } => vec![
                    carry_out_slice(cake, t, repo, slice, plan_sha256)
                        .unwrap_or_else(|e| format!("{slice}: nothing was sent: {e:#}")),
                ],
                Order::Plan {
                    repo,
                    slices,
                    plan_sha256,
                    ..
                } => carry_out_plan(cake, t, repo, *slices, plan_sha256, from)
                    .unwrap_or_else(|e| vec![format!("{repo}: nothing was sent: {e:#}")]),
                Order::Stand { repo, branch, .. }
                | Order::StandPush { repo, branch, .. }
                | Order::StandPushMerge { repo, branch, .. } => vec![format!(
                    "{repo} {branch}: nothing was sent: a stand order is carried out only on {STAND_SIGNER}'s own signature"
                )],
                Order::UpToMain { .. } => unreachable!("answered above"),
            }
        }
    }
}

/// Read the inbox once and act on every new message. `state` holds the ids already answered.
/// `plans`: where the plan copy of an order's wip commit goes (`signed_plan::at_order`).
pub fn serve_once(
    cake: &str,
    chitin: &str,
    title: &str,
    targets: &Targets,
    state: &Path,
    plans: &crate::signed_plan::Plans,
) -> Result<()> {
    std::fs::create_dir_all(state)?;
    // the up-to-main orders being followed: an answer for each whose pipeline row moved (this pass
    // may have been woken by the pipeline's rewrite rather than by the inbox)
    for (to, lines) in up_to_main::follow_up(targets.up_to_main.as_ref(), state) {
        for r in pack(&lines, 780) {
            run(state, chitin, &["say", "--as", title, &to, &r])?;
        }
    }
    let done_path = state.join("done");
    let done = std::fs::read_to_string(&done_path).unwrap_or_default();
    let raw = run(state, chitin, &["inbox", "--as", title, "--json"])?;
    let msgs: Vec<Value> = match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Array(a)) => a,
        _ => raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect(),
    };
    for m in msgs {
        let id = m["msg_id"].as_str().unwrap_or("").to_string();
        if id.is_empty() || done.lines().any(|l| l == id) {
            continue;
        }
        let from = m["from"].as_str().unwrap_or("");
        let text = m["text"].as_str().unwrap_or("");
        // only a listed sender's word moves anything (bobby by default); every message is still answered once
        // (the same rule for both forms of order); a one-slice reply is one line, a plan's is one per slice
        // a stand order is Bobby's own signature alone, whatever `senders` lists: answered
        // "nothing was sent" for anyone else, listed or not, before the senders gate, and
        // carried out for him past it, whether or not the list names him
        let order = parse(text);
        let not_bobbys_stand = match order.as_ref().and_then(|o| o.bobbys_own().map(|b| (o.repo(), b))) {
            Some((repo, branch)) if from != STAND_SIGNER => Some(format!(
                "{repo} {branch}: nothing was sent: a stand order pushes a branch, and only {STAND_SIGNER}'s own signature orders that; {from} is not {STAND_SIGNER}"
            )),
            _ => None,
        };
        let bobbys_stand = order.as_ref().is_some_and(|o| o.bobbys_own().is_some()) && from == STAND_SIGNER;
        // revoking a delegation narrows, so any verified sender's word does it
        let revoked = targets.delegation.as_ref().and_then(|g| g.revoke_reply(text));
        let replies: Vec<String> = if let Some(r) = revoked {
            vec![r]
        } else if let Some(r) = not_bobbys_stand {
            vec![r]
        } else if !bobbys_stand && !targets.senders.iter().any(|s| s == from) {
            // an unlisted sender's serve order is answered only when a delegation names it
            match (&targets.delegation, &order) {
                (Some(g), Some(o)) => g.consider(cake, targets, state, &id, from, text, o, plans),
                _ => vec![],
            }
        } else {
            match order {
                None => vec![NOT_AN_ORDER.to_string()],
                // a stand order finds its target whatever the case of the name (GitHub's names
                // are case-insensitive); the clone's URL and GitHub's answer are held to it below
                Some(Order::Stand {
                    repo,
                    branch,
                    old,
                    new,
                }) => match targets.targets.iter().find(|t| t.repo.eq_ignore_ascii_case(&repo)) {
                    None => vec![format!("{repo}: not a cake-serve target; nothing was sent")],
                    // a defence in depth: refused above for anyone but Bobby
                    Some(_) if from != STAND_SIGNER => vec![format!(
                        "{repo} {branch}: nothing was sent: only {STAND_SIGNER}'s own signature orders a stand"
                    )],
                    Some(t) => vec![
                        carry_out_stand(t, &repo, &branch, &old, &new).unwrap_or_else(|e| {
                            format!("{repo} {branch}: nothing was sent: {e:#}")
                        }),
                    ],
                },
                Some(Order::StandPush {
                    repo,
                    branch,
                    lease,
                    tip,
                }) => match targets.targets.iter().find(|t| t.repo.eq_ignore_ascii_case(&repo)) {
                    None => vec![format!("{repo}: not a cake-serve target; nothing was sent")],
                    Some(_) if from != STAND_SIGNER => vec![format!(
                        "{repo} {branch}: nothing was sent: only {STAND_SIGNER}'s own signature orders a stand"
                    )],
                    Some(t) => vec![
                        carry_out_stand_push(t, targets.hub.as_deref(), &repo, &branch, &lease, &tip).unwrap_or_else(|e| {
                            format!("{repo} {branch}: nothing was sent: {e:#}")
                        }),
                    ],
                },
                Some(Order::StandPushMerge {
                    repo,
                    branch,
                    lease,
                    tip,
                    shown,
                }) => match targets.targets.iter().find(|t| t.repo.eq_ignore_ascii_case(&repo)) {
                    None => vec![format!("{repo}: not a cake-serve target; nothing was sent")],
                    Some(_) if from != STAND_SIGNER => vec![format!(
                        "{repo} {branch}: nothing was sent: only {STAND_SIGNER}'s own signature orders a stand"
                    )],
                    Some(t) => vec![
                        stand_merge::carry_out(t, &repo, &branch, &lease, &tip, &shown).unwrap_or_else(|e| {
                            format!("{repo} {branch}: nothing was sent: {e:#}")
                        }),
                    ],
                },
                // a serve order (one slice or a plan) or an up-to-main order
                Some(o) => serve_order(cake, targets, state, &id, &o, from, plans),
            }
        };
        // the reply goes on the order's own thread (its conversation, in reply to its msg_id), so a refused or failed
        // serve shows up where the order was signed, not as an unthreaded line in the sender's inbox
        let conversation = m["conversation_id"].as_str().unwrap_or("");
        let thread: Vec<&str> = if conversation.is_empty() {
            vec![]
        } else {
            vec!["--conversation", conversation, "--in-reply-to", id.as_str()]
        };
        for r in pack(&replies, 780) {
            let mut args = vec!["say", "--as", title];
            args.extend(&thread);
            args.extend([from, r.as_str()]);
            run(state, chitin, &args)?;
        }
        let _ = run(state, chitin, &["ack", &id, "done"]);
        std::fs::write(&done_path, format!("{done}{id}\n"))?;
        return serve_once(cake, chitin, title, targets, state, plans);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_branches_are_slice_branches_and_trunks_and_wips_are_not() {
        for b in ["pr/1", "stack/pay", "cake/buildbarn-remote", "quality/buildbarn-remote"] {
            assert!(is_slice_branch(b), "{b}");
        }
        for b in ["main", "wip/bdelanghe", "quality", "qualityx/a", "backup/wip-origin-1"] {
            assert!(!is_slice_branch(b), "{b}");
        }
        // quality/ admits exactly one lowercase slug: nothing nested under it
        let long = format!("quality/{}", "a".repeat(101));
        for b in [
            "quality/",
            "quality/a/b",
            "quality/release/1",
            "quality/Pay",
            "quality/-x",
            "quality/x_y",
            "quality/x.y",
            "quality/x..y",
            long.as_str(),
        ] {
            assert!(!is_slice_branch(b), "{b}");
        }
        assert!(is_slice_branch(&format!("quality/{}", "a".repeat(100))));
        assert!(is_slice_branch("quality/1-pay-gate"));
    }

    #[test]
    fn empathic_heads_must_be_pr_branches_and_other_repos_keep_every_slice_prefix() {
        for b in ["cake/buildbarn-remote", "quality/buildbarn-remote"] {
            let why = refused_head("empathic/clax", b).expect(b);
            assert!(why.contains("head_prefix = 'pr/'"), "{why}");
            assert_eq!(refused_head("bdelanghe/cake", b), None, "{b}");
        }
        for b in ["pr/buildbarn-remote", "stack/1-pay"] {
            assert_eq!(refused_head("empathic/clax", b), None, "{b}");
        }
    }

    fn sha() -> String {
        "a".repeat(64)
    }

    #[test]
    fn both_forms_parse() {
        let sha = sha();
        assert_eq!(
            parse(&format!("cake serve o/r pr/1 plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "pr/1".into(),
                wip: None,
                plan_sha256: sha.clone(),
            })
        );
        assert_eq!(
            parse(&format!("cake serve o/r all 13 slices plan {sha}")),
            Some(Order::Plan {
                repo: "o/r".into(),
                slices: 13,
                wip: None,
                plan_sha256: sha.clone(),
            })
        );
    }

    const OLD: &str = "1111111111111111111111111111111111111111";
    const NEW: &str = "2222222222222222222222222222222222222222";

    #[test]
    fn a_stand_order_parses() {
        assert_eq!(
            parse(&format!("cake stand empathic/r pr/x {OLD} {NEW}")),
            Some(Order::Stand {
                repo: "empathic/r".into(),
                branch: "pr/x".into(),
                old: OLD.into(),
                new: NEW.into(),
            })
        );
        assert_eq!(
            parse(&format!("cake stand o/r feature {OLD} {NEW}")).map(|o| o.repo().to_string()),
            Some("o/r".into())
        );
    }

    #[test]
    fn a_malformed_stand_order_is_not_an_order() {
        let sha = sha();
        for text in [
            // short, long, uppercase or non-hex ids
            format!("cake stand o/r pr/x {} {NEW}", &OLD[..39]),
            format!("cake stand o/r pr/x {OLD} {}", &NEW[..7]),
            format!("cake stand o/r pr/x {OLD}1 {NEW}"),
            format!("cake stand o/r pr/x {} {NEW}", OLD.replace('1', "A")),
            format!("cake stand o/r pr/x {OLD} {}", NEW.replace('2', "g")),
            format!("cake stand o/r pr/x {OLD} {sha}"),
            // the same commit twice: nothing to push
            format!("cake stand o/r pr/x {OLD} {OLD}"),
            // a word too many or too few, or in another place
            format!("cake stand o/r pr/x {OLD} {NEW} now"),
            format!("cake stand o/r {OLD} {NEW}"),
            format!("please cake stand o/r pr/x {OLD} {NEW}"),
            format!("cake stands o/r pr/x {OLD} {NEW}"),
            format!("cake stand o pr/x {OLD} {NEW}"),
            format!("cake stand o/r/x pr/x {OLD} {NEW}"),
            // a branch that is a refspec, an option, a ref path, HEAD, a wip or not a branch name
            format!("cake stand o/r pr/x:main {OLD} {NEW}"),
            format!("cake stand o/r +pr/x {OLD} {NEW}"),
            format!("cake stand o/r --all {OLD} {NEW}"),
            format!("cake stand o/r refs/heads/pr/x {OLD} {NEW}"),
            format!("cake stand o/r HEAD {OLD} {NEW}"),
            format!("cake stand o/r wip/bob {OLD} {NEW}"),
            format!("cake stand o/r pr/../main {OLD} {NEW}"),
            format!("cake stand o/r pr/x~1 {OLD} {NEW}"),
            format!("cake stand o/r pr/* {OLD} {NEW}"),
            format!("cake stand o/r pr/x. {OLD} {NEW}"),
            format!("cake stand o/r pr/x.lock {OLD} {NEW}"),
            format!("cake stand o/r pr@{{1}} {OLD} {NEW}"),
        ] {
            assert_eq!(parse(&text), None, "{text}");
        }
    }

    #[test]
    fn a_slice_named_all_is_still_a_slice_order() {
        let sha = sha();
        assert_eq!(
            parse(&format!("cake serve o/r all plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "all".into(),
                wip: None,
                plan_sha256: sha.clone(),
            })
        );
    }

    #[test]
    fn a_malformed_plan_order_is_not_an_order() {
        let sha = sha();
        for text in [
            format!("cake serve o/r all 02 slices plan {sha}"),
            format!("cake serve o/r all 0 slices plan {sha}"),
            format!("cake serve o/r all +2 slices plan {sha}"),
            format!("cake serve o/r all two slices plan {sha}"),
            format!("cake serve o/r all 2 slices plan {}", sha.to_uppercase()),
            format!("cake serve o/r all 2 slices plan {sha} now"),
            format!("please cake serve o/r all 2 slices plan {sha}"),
            format!("cake serve o/r all 2 slice plan {sha}"),
            format!("cake serve o/r all 2 slices {sha}"),
            format!("cake serve o all 2 slices plan {sha}"),
            format!("cake serve o/r all 99999999999999999999999999 slices plan {sha}"),
            format!("cake serve o/r all 2 slices plan {}", &sha[..63]),
        ] {
            assert_eq!(parse(&text), None, "{text}");
        }
    }

    /// Both forms may name the wip commit they were listed at, before `plan`; a slice named `all`
    /// or `wip` is still a slice.
    #[test]
    fn both_forms_may_name_their_wip_commit() {
        let (sha, c) = (sha(), "c".repeat(40));
        assert_eq!(
            parse(&format!("cake serve o/r pr/1 wip {c} plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "pr/1".into(),
                wip: Some(c.clone()),
                plan_sha256: sha.clone(),
            })
        );
        assert_eq!(
            parse(&format!("cake serve o/r all 2 slices wip {c} plan {sha}")),
            Some(Order::Plan {
                repo: "o/r".into(),
                slices: 2,
                wip: Some(c.clone()),
                plan_sha256: sha.clone(),
            })
        );
        assert_eq!(
            parse(&format!("cake serve o/r all wip {c} plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "all".into(),
                wip: Some(c.clone()),
                plan_sha256: sha.clone(),
            })
        );
        assert_eq!(
            parse(&format!("cake serve o/r wip plan {sha}")),
            Some(Order::Slice {
                repo: "o/r".into(),
                slice: "wip".into(),
                wip: None,
                plan_sha256: sha.clone(),
            })
        );
        for text in [
            // not a full commit id, or not lowercase, or in the wrong place
            format!("cake serve o/r pr/1 wip {} plan {sha}", &c[..39]),
            format!("cake serve o/r pr/1 wip {} plan {sha}", c.to_uppercase()),
            format!("cake serve o/r pr/1 wip wip/bdelanghe plan {sha}"),
            format!("cake serve o/r wip {c} pr/1 plan {sha}"),
            format!("cake serve o/r all 2 slices wip {c} {sha}"),
            format!("cake serve o/r all 2 slices wip {c} wip {c} plan {sha}"),
        ] {
            assert_eq!(parse(&text), None, "{text}");
        }
    }

    fn branch(slice: &str, was: Option<&str>, commit: &str) -> Branch {
        Branch {
            slice: slice.into(),
            branch: format!("cake/{slice}"),
            commit: commit.into(),
            was: was.map(String::from),
            was_signed: false,
            requests_sha256: "b".repeat(64),
            effects: vec![],
            acts: vec![],
        }
    }

    #[test]
    fn the_plan_order_text_is_the_format_line_the_request_hash_and_one_line_per_slice() {
        let text = plan_order_text(
            &sha(),
            &WipPush {
                commit: "w1".into(),
                ..Default::default()
            },
            &[branch("pr/1", None, "c1"), branch("pr/2", Some("c0"), "c2")],
        );
        assert_eq!(
            text,
            format!(
                "cake plan order v3\n{}\nwip none none none w1\npr/1 cake/pr/1 none c1 {b}\npr/2 cake/pr/2 c0 c2 {b}\n",
                sha(),
                b = "b".repeat(64)
            )
        );
        let pushed = WipPush {
            branch: Some("wip/x".into()),
            was: Some("w0".into()),
            commit: "w1".into(),
            url: Some("git@github.com:o/r.git".into()),
            ..Default::default()
        };
        assert!(pushed.pushes());
        assert!(
            plan_order_text(&sha(), &pushed, &[]).contains("\nwip wip/x git@github.com:o/r.git w0 w1\n")
        );
    }

    #[test]
    fn the_wip_is_pushed_only_when_origin_holds_another_commit_for_its_branch() {
        let w = |branch: Option<&str>, was: Option<&str>| WipPush {
            branch: branch.map(Into::into),
            was: was.map(Into::into),
            commit: "w1".into(),
            ..Default::default()
        };
        assert!(w(Some("wip/x"), Some("w0")).pushes());
        // origin already has the pinned wip
        assert!(!w(Some("wip/x"), Some("w1")).pushes());
        // origin has no such branch: its first push is its owner's
        assert!(!w(Some("wip/x"), None).pushes());
        // the target names no branch
        assert!(!w(None, Some("w0")).pushes());
    }

    #[test]
    fn the_plan_order_hash_covers_each_commit_and_what_origin_holds() {
        // every pull request already matches the plan: there are no requests, so the request
        // hash is the constant sha256 of `[]`. The order's hash is still the plan's own.
        let no_requests = cake_core::pins::sha256("[]");
        let none = WipPush {
            commit: "w1".into(),
            ..Default::default()
        };
        let h = |bs: &[Branch]| plan_order_hash(&no_requests, &none, bs);
        let a = h(&[branch("pr/1", None, "c1"), branch("pr/2", None, "c2")]);
        assert!(is_sha256(&a), "{a}");
        assert_ne!(a, no_requests);
        // the same plan gives the same hash
        assert_eq!(
            a,
            h(&[branch("pr/1", None, "c1"), branch("pr/2", None, "c2")])
        );
        // one slice's commit changed, every request the same
        assert_ne!(
            a,
            h(&[branch("pr/1", None, "c1"), branch("pr/2", None, "c3")])
        );
        // origin holds something for a branch that the order was listed without
        assert_ne!(
            a,
            h(&[branch("pr/1", Some("c0"), "c1"), branch("pr/2", None, "c2")])
        );
        // the slices in another order
        assert_ne!(
            a,
            h(&[branch("pr/2", None, "c2"), branch("pr/1", None, "c1")])
        );
        // a slice's own request hash changed
        let mut other = branch("pr/2", None, "c2");
        other.requests_sha256 = "c".repeat(64);
        assert_ne!(a, h(&[branch("pr/1", None, "c1"), other]));
        // the wip: its pinned commit, its branch, or what origin holds for it changed
        let bs = [branch("pr/1", None, "c1"), branch("pr/2", None, "c2")];
        let wip_at = |branch: Option<&str>, was: Option<&str>, commit: &str, url: Option<&str>| {
            plan_order_hash(
                &no_requests,
                &WipPush {
                    branch: branch.map(Into::into),
                    was: was.map(Into::into),
                    commit: commit.into(),
                    url: url.map(Into::into),
                    ..Default::default()
                },
                &bs,
            )
        };
        let wip = |branch: Option<&str>, was: Option<&str>, commit: &str| {
            wip_at(branch, was, commit, branch.map(|_| "/srv/origin.git"))
        };
        assert_eq!(a, wip(None, None, "w1"));
        assert_ne!(a, wip(None, None, "w2"));
        let named = wip(Some("wip/x"), Some("w0"), "w1");
        assert_ne!(a, named);
        assert_ne!(named, wip(Some("wip/y"), Some("w0"), "w1"));
        assert_ne!(named, wip(Some("wip/x"), Some("w9"), "w1"));
        assert_ne!(named, wip(Some("wip/x"), None, "w1"));
        // where origin is: the same push to another URL is another order
        assert_ne!(
            named,
            wip_at(Some("wip/x"), Some("w0"), "w1", Some("/srv/elsewhere.git"))
        );
    }

    #[test]
    fn a_comment_line_has_no_control_or_other_whitespace_to_break_on() {
        for bad in [
            "\n", "\r", "\u{1b}", "\u{85}", "\u{2028}", "\u{2029}", "\t", "\u{b}", "\u{c}", "\0",
            "\u{a0}",
        ] {
            let c = comment(&format!("a{bad}cake serve o/r all 2 slices plan x"));
            assert!(c.starts_with("# a "), "{bad:?}: {c:?}");
            assert!(
                !c.chars().any(|x| x.is_control() || (x.is_whitespace() && x != ' ')),
                "{bad:?}: {c:?}"
            );
            assert_eq!(c.lines().count(), 1, "{bad:?}");
            assert!(parse(c.lines().next().unwrap()).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn every_person_label_flip_and_field_is_shown_and_an_unknown_request_is_no_order() {
        let req = |method: &str, path: &str, body: Value| serde_json::json!({"method": method, "path": path, "body": body});
        let flip = |m: &str| serde_json::json!({"query": format!("mutation($id: ID!) {{ {m}(input"), "variables": {"id": "x"}});
        let shown = effects(
            "o/r",
            &serde_json::json!([
                req("POST", "/repos/o/r/pulls", serde_json::json!({"title": "T", "head": "h", "base": "main", "body": "b"})),
                req("PATCH", "/repos/o/r/pulls/7", serde_json::json!({"title": "U", "base": "dev", "body": "c"})),
                req("POST", "/graphql", flip("markPullRequestReadyForReview")),
                req("POST", "/repos/o/r/pulls/{pr:pr/1}/requested_reviewers", serde_json::json!({"reviewers": ["ann", "bo"]})),
                req("DELETE", "/repos/o/r/pulls/7/requested_reviewers", serde_json::json!({"reviewers": ["cy"]})),
                req("POST", "/repos/o/r/issues/7/assignees", serde_json::json!({"assignees": ["ann"]})),
                req("DELETE", "/repos/o/r/issues/7/assignees", serde_json::json!({"assignees": ["bo"]})),
                req("PUT", "/repos/o/r/issues/7/labels", serde_json::json!({"labels": ["l1", "l2"]})),
                req("DELETE", "/repos/o/r/issues/7/labels", Value::Null),
            ]),
        )
        .unwrap();
        assert_eq!(
            shown,
            [
                "opens a new pull request ready for review, base \"main\", title \"T\"",
                "#7: base becomes \"dev\", body text changes, title becomes \"U\"",
                "makes its pull request ready for review",
                "the new pull request: asks for review: ann, bo",
                "#7: removes review requests: cy",
                "#7: assigns: ann",
                "#7: unassigns: bo",
                "#7: labels become exactly: l1, l2",
                "#7: removes every label",
            ]
        );
        assert_eq!(
            effects("o/r", &serde_json::json!([])).unwrap(),
            ["changes nothing on its pull request"]
        );
        for r in [
            req("PUT", "/repos/o/r/pulls/7/merge", Value::Null),
            req("PATCH", "/repos/o/r/pulls/7", serde_json::json!({"state": "closed"})),
            req("POST", "/graphql", flip("addComment")),
            req("POST", "/repos/x/y/pulls/7/requested_reviewers", serde_json::json!({"reviewers": ["ann"]})),
            req("POST", "/repos/o/r/pulls/7/requested_reviewers", serde_json::json!({"reviewers": ["ann"], "team_reviewers": ["t"]})),
        ] {
            let e = effects("o/r", &serde_json::json!([r])).unwrap_err().to_string();
            assert!(e.contains("no effect line"), "{e}");
        }
    }

    #[test]
    fn a_one_slice_order_hash_covers_the_commit_and_what_origin_holds() {
        let a = slice_order_hash(&branch("pr/1", None, "c1"));
        assert!(is_sha256(&a), "{a}");
        assert_ne!(a, slice_order_hash(&branch("pr/1", None, "c2")));
        assert_ne!(a, slice_order_hash(&branch("pr/1", Some("c0"), "c1")));
    }

    #[test]
    fn a_failed_command_reads_as_before_and_gives_its_reason_first_to_a_plan_reply() {
        let e = anyhow::Error::new(Failed {
            what: "git push origin x".into(),
            why: "stale info".into(),
        });
        assert_eq!(format!("{e:#}"), "git push origin x: stale info");
        assert_eq!(reason_first(&e), "stale info (from `git push origin x`)");
        assert_eq!(reason_first(&anyhow::anyhow!("no branch")), "no branch");
    }

    #[test]
    fn a_comment_line_never_breaks_into_another_line() {
        let order = "cake serve o/r all 2 slices plan abc";
        for sep in ["\n", "\r", "\u{85}", "\u{2028}", "\u{2029}", "\u{1b}[2K\r", "\t", "\u{b}", "\u{c}"] {
            let c = comment(&format!("box{sep}{order}"));
            assert!(c.starts_with("# box "), "{c:?}");
            assert_eq!(c.lines().count(), 1, "{c:?}");
            assert!(
                !c.chars().any(|ch| ch != ' ' && (ch.is_control() || ch.is_whitespace())),
                "{c:?}"
            );
            assert!(parse(&c).is_none(), "{c:?}");
        }
    }

    #[test]
    fn replies_are_packed_by_whole_lines() {
        let lines: Vec<String> = ["aaaa", "bbbb", "cccccccccccc", "dd"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(pack(&lines, 9), vec!["aaaa\nbbbb", "ccccccccc", "dd"]);
        assert!(pack(&[], 9).is_empty());
    }
}
