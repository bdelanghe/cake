//! `cake pr open --approval <id>`: one first push of one new branch, then one ready pull
//! request from it, on one of Bobby's signs (`cake-pr-open/v1`,
//! ~/.lobby/ops/decisions/PROPOSAL-cake-pr-open-v1-block-2026-12-19.md).
//!
//! The block the signed text ends in:
//!
//! ```text
//! cake-pr-open/v1
//! approval: <12 lowercase hex, this sign's own id>
//! operation: pr-open
//! repo: <owner/name>
//! branch: refs/heads/<name>
//! base: refs/heads/<name>
//! commit: <40 lowercase hex, not zeroes>
//! expires: <YYYY-MM-DDTHH:MM:SSZ>
//! end cake-pr-open/v1
//! ```
//!
//! The steps, in order ([`run`]). Everything that can be checked before the spend is (the void
//! list, the verify, the local commit, the branch absent at the destination, no open pull request
//! from it, the clock), and a refusal there leaves the sign unspent. Every stop after chitin has
//! spent it says `approval <id>: sign spent, nothing landed, needs a fresh sign: <why>`, and a
//! rerun then refuses at chitin:
//! 1. `--approval` is 12 lowercase hex (without it, `cake pr open` refuses as it always has where
//!    the push policy requires a signature);
//! 2. the void list, read now, does not name the id;
//! 3. a read-only `chitin intent verify ID --subject git:C --json` (C: the local branch's head):
//!    ok, the same id, signer bobby, the stored text's sha256 the verdict's, a block equal to
//!    exactly this id, `--github-repo`, `refs/heads/<--head>`, `refs/heads/<--base>` and C, not
//!    expired by the clock read then, `authorizes` not true, `ledger` exactly `instances/v1`
//!    (chitin#273, [`cake_core::chitin_ledger::require`], checked first, so a wrong or missing
//!    ledger refuses with the sign intact), and chitin's own parse of the block (`block`, exactly
//!    eight keys) equal to cake's;
//! 4. C is a commit by object id only, and the head is no wip, no trunk and not the base;
//! 5. the remote (the URL the caller pinned) has no such branch and has the base, and no pull
//!    request from the branch is open. A dry run stops here and says what it would do;
//! 6. the clock again, then the spend: `--consume cake-pr-open` must exit 0 with ok,
//!    `authorizes: true`, `consumed.executor == "cake-pr-open"`, `ledger` exactly `instances/v1`,
//!    `block` equal to cake's, and the id, signer and digest of step 3;
//! 7. the void list again, and the clock again: the last checks before the push;
//! 8. one sealed create-only push of C to `refs/heads/<head>` ([`cake_core::sealed_git`]); only
//!    git's porcelain `*` for exactly that ref says this push created it, and only then does the
//!    outcome say "pushed";
//! 9. the ready pull request, with no reviewers and no assignees. If that fails after a proven
//!    push, cake says exactly that.
//!
//! The withdraw window: a withdraw is seen only through the void list, read at step 2 and again
//! at step 7. One written after the step-7 read, while the push runs, does not stop it, and until
//! chitin#271 lands chitin's withdraw does not write the void list at all, so only lines cake's
//! operators add there count.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use cake_core::chitin_intent::{self, Verdict};
use cake_core::sealed_git::{Sealed, Status};
use serde_json::{Value, json};

use crate::pr_open::{Opts, Outcome};

/// The executor name the sign is spent under.
pub const CONSUMER: &str = "cake-pr-open";
pub const KIND: &str = "cake-pr-open/v1";
const OPERATION: &str = "pr-open";
const KEYS: [&str; 7] = ["approval", "operation", "repo", "branch", "base", "commit", "expires"];
/// Families the signed text never mentions: chitin refuses any `cake-land/` outright.
const OTHERS: [&str; 2] = ["cake-land/", "cake-box-push/"];

/// What a signed `cake pr open` runs with, all chosen by its caller (main.rs) from fixed
/// sources and none read from the environment here.
pub struct Signed<'a> {
    pub approval: &'a str,
    /// git, ssh, gh (as git's credential helper) and the home, by absolute path
    pub sealed: &'a Sealed,
    pub chitin: &'a Path,
    /// chitin's state directory: approved/<id>.json, and chitin's own `CHITIN_STATE_DIR`
    pub chitin_state: &'a Path,
    /// the void list (absent: no list was ever written)
    pub void_list: &'a Path,
    /// the URL (or, in tests, the local bare repository) the branch is read from and pushed to
    pub destination: &'a str,
    /// the one signer whose sign opens the pull request
    pub signer: &'a str,
    /// unix seconds, read again at each expiry check
    pub clock: &'a dyn Fn() -> u64,
}

/// A `cake-pr-open/v1` block.
#[derive(Debug, PartialEq, Eq)]
pub struct Block {
    pub approval: String,
    pub repo: String,
    pub branch: String,
    pub base: String,
    pub commit: String,
    pub expires: u64,
    /// `expires` as signed, the text chitin#273 echoes
    pub expires_text: String,
}

/// The `cake-pr-open/v1` block at the very end of `text`, read strictly
/// ([`chitin_intent::block_fields`]).
pub fn parse_block(text: &str) -> Result<Block> {
    let v = chitin_intent::block_fields(text, KIND, &KEYS, &OTHERS)?;
    let &[approval, operation, repo, branch, base, commit, expires] = v.as_slice() else {
        bail!("the block has {} fields, not {}", v.len(), KEYS.len())
    };
    if !chitin_intent::is_approval_id(approval) {
        bail!("the block's approval {approval:?} is not 12 lowercase hex");
    }
    if operation != OPERATION {
        bail!("the block's operation is {operation:?}, not {OPERATION}");
    }
    cake_sign::repo_name(repo).map_err(|e| anyhow!("the block's repo {repo:?}: {e:#}"))?;
    for (key, r) in [("branch", branch), ("base", base)] {
        let name = r.strip_prefix("refs/heads/").unwrap_or("");
        if name.is_empty() {
            bail!("the block's {key} {r:?} is not refs/heads/<name>");
        }
    }
    if branch == base {
        bail!("the block's branch is its base");
    }
    let zeroes = "0".repeat(40);
    if commit.len() != 40
        || !commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || commit == zeroes
    {
        bail!("the block's commit {commit:?} is not 40 lowercase hex other than zeroes");
    }
    let expires_text = expires.to_string();
    let expires = chitin_intent::utc_seconds(expires)
        .ok_or_else(|| anyhow!("the block's expires {expires:?} is not YYYY-MM-DDTHH:MM:SSZ"))?;
    Ok(Block {
        approval: approval.into(),
        repo: repo.into(),
        branch: branch.into(),
        base: base.into(),
        commit: commit.into(),
        expires,
        expires_text,
    })
}

/// The nine steps of the module doc, for `o` (already checked: a title, no wip) on `s`'s sign.
pub(crate) fn run(o: &Opts, s: &Signed, gr: &str) -> Result<Outcome> {
    let id = s.approval;
    // 1
    if !chitin_intent::is_approval_id(id) {
        bail!("pr open: --approval {id:?} is not a sign id (12 lowercase hex); nothing was sent and no sign was read");
    }
    let unspent = |why: String| anyhow!("approval {id}: {why}. Nothing was pushed, and the sign was not spent");
    // one wording for every stop after chitin has spent the sign ("Where a sign is spent without
    // its effect" in the PR that added this)
    let spent = |why: String| anyhow!("approval {id}: sign spent, nothing landed, needs a fresh sign: {why}");
    let branch = format!("refs/heads/{}", o.head);
    let base = format!("refs/heads/{}", o.base);
    let void_path = s.void_list.to_string_lossy();
    let not_void = || -> Result<()> {
        let list = crate::accept::void_list(&void_path, false)?;
        crate::accept::not_void(&list, &void_path, id)
    };

    // 2
    not_void().map_err(|e| unspent(format!("{e:#}")))?;

    // 3
    let c = s
        .sealed
        .rev(o.repo, &format!("{branch}^{{commit}}"))
        .map_err(|e| unspent(format!("{e:#}")))?
        .ok_or_else(|| unspent(format!("there is no local branch {}", o.head)))?;
    let v = chitin_intent::verify(s.sealed, s.chitin, s.chitin_state, id, &c, None)
        .map_err(|e| unspent(format!("{e:#}")))?;
    // the ledger first: chitin#273 names it on every answer, refusals included
    cake_core::chitin_ledger::require(v.ledger.as_deref(), "read-only verify")
        .map_err(|e| unspent(format!("{e:#}")))?;
    if !v.exit_ok || !v.ok {
        return Err(unspent(format!("chitin refused it: {}", v.reason)));
    }
    if v.id.as_deref() != Some(id) {
        return Err(unspent(format!("chitin verified {:?}, not {id}", v.id)));
    }
    if v.signer.as_deref() != Some(s.signer) {
        return Err(unspent(format!(
            "the signer is {}, and only {} opens this pull request",
            v.signer.as_deref().unwrap_or("missing"),
            s.signer
        )));
    }
    let text = chitin_intent::approved_text(s.chitin_state, id).map_err(|e| unspent(format!("{e:#}")))?;
    if v.text_sha256.as_deref() != Some(cake_core::pins::sha256(&text).as_str()) {
        return Err(unspent("the stored text is not the text chitin verified".into()));
    }
    let b = parse_block(&text).map_err(|e| unspent(format!("the signed text has no valid {KIND} block ({e:#})")))?;
    let asked = Block {
        approval: id.into(),
        repo: gr.into(),
        branch: branch.clone(),
        base: base.clone(),
        commit: c.clone(),
        expires: b.expires,
        expires_text: b.expires_text.clone(),
    };
    chitin_block_ok(v.block.as_ref(), &b).map_err(|why| unspent(format!("read-only verify: {why}")))?;
    if b != asked {
        return Err(unspent(format!(
            "the block binds approval {}, {} {} into {} at {}, not approval {id}, {gr} {branch} into {base} at {c}",
            b.approval, b.repo, b.branch, b.base, b.commit
        )));
    }
    let unexpired = |when: &str| -> std::result::Result<(), String> {
        let now = (s.clock)();
        if now >= b.expires {
            return Err(format!(
                "the sign expired at {} and it is {} ({when})",
                crate::land_prs::utc(b.expires),
                crate::land_prs::utc(now)
            ));
        }
        Ok(())
    };
    unexpired("at the read-only verify").map_err(unspent)?;
    if v.authorizes == Some(true) {
        return Err(unspent("chitin's read-only verify says it authorizes; only a spend does".into()));
    }

    // 4
    s.sealed.commit_only(o.repo, &c).map_err(|e| unspent(format!("{e:#}")))?;
    let r = cake_gh::client::repository(o.github, gr).map_err(|e| unspent(format!("{e:#}")))?;
    let full = r.full_name.map(|n| n.to_ascii_lowercase()).unwrap_or_default();
    if full != gr.to_ascii_lowercase() {
        return Err(unspent(format!(
            "GitHub answers {gr} with {full:?}: renamed, transferred or unread"
        )));
    }
    // the trunks: GitHub's default branch, the base and the fixed names. Not `trunk::trunks`,
    // which reads the clone's record of --remote's HEAD with the git on PATH: this push does not
    // go to --remote, and no program here comes from PATH
    let default = r.default_branch.trim().trim_start_matches("refs/heads/");
    if default.is_empty() {
        return Err(unspent(format!("{gr}'s default branch was not read from GitHub")));
    }
    let mut trunks: Vec<String> = cake_core::trunk::ALWAYS.iter().map(|t| t.to_string()).collect();
    trunks.extend([default.to_string(), o.base.to_string()]);
    cake_core::trunk::refuse("pr open", o.head, &trunks).map_err(|e| unspent(format!("{e:#}")))?;

    // 5
    let sandbox = s.sealed.sandbox(o.repo, &c).map_err(|e| unspent(format!("{e:#}")))?;
    let there = sandbox
        .remote_ref(s.destination, &branch)
        .map_err(|e| unspent(format!("{e:#}")))?;
    if let Some(there) = there {
        return Err(unspent(format!(
            "{} already has {branch} (at {there}), and this sign is for its first push",
            s.destination
        )));
    }
    if sandbox
        .remote_ref(s.destination, &base)
        .map_err(|e| unspent(format!("{e:#}")))?
        .is_none()
    {
        return Err(unspent(format!("{} has no {base}", s.destination)));
    }
    let owner = gr.split('/').next().unwrap_or_default();
    let (st, open) = send(
        o.github,
        "GET",
        format!("/repos/{gr}/pulls?state=open&head={owner}:{}", o.head),
        Value::Null,
    )
    .map_err(|e| unspent(format!("{e:#}")))?;
    if st >= 300 {
        return Err(unspent(format!("reading {gr}'s open pull requests answered {st}: {open}")));
    }
    if let Some(p) = open.as_array().and_then(|a| a.first()) {
        return Err(unspent(format!(
            "a pull request is already open from {}: #{} {}",
            o.head,
            p["number"],
            p["html_url"].as_str().unwrap_or("")
        )));
    }
    // ready: no `draft` field (cake-gh lib.rs, "every PR opens ready"); no reviewers or assignees
    let pr = json!({"head": o.head, "base": o.base, "title": o.title, "body": o.body});
    let argv = cake_core::trunk::create_push_args("pr open", s.destination, o.head, &c, &trunks)
        .map_err(|e| unspent(format!("{e:#}")))?;
    if !o.apply {
        return Ok(Outcome {
            push: Some(argv.clone()),
            pr,
            opened: None,
            said: vec![
                format!("approval {id}: verified (read only, not spent): {gr} {branch} at {c} into {base}, until {}", crate::land_prs::utc(b.expires)),
                format!("would spend approval {id} at chitin as {CONSUMER}"),
                format!("would create (sealed, create only, by commit id): git {}", argv.join(" ")),
            ],
        });
    }

    // 6
    unexpired("before the spend").map_err(unspent)?;
    let sp = chitin_intent::verify(s.sealed, s.chitin, s.chitin_state, id, &c, Some(CONSUMER))
        .map_err(|e| spent(format!("chitin's answer to the spend cannot be read ({e:#})")))?;
    spend_ok(&v, &sp, &b).map_err(|why| {
        if sp.exit_ok && sp.ok {
            spent(why)
        } else {
            anyhow!("approval {id}: chitin did not spend it: {why}. Nothing was pushed; a sign already spent needs a new sign")
        }
    })?;
    let mut said = vec![format!("approval {id}: spent at chitin as {CONSUMER}")];

    // 7
    not_void().map_err(|e| spent(format!("{e:#}")))?;
    unexpired("after the spend, before the push").map_err(spent)?;

    // 8
    match sandbox.create(s.destination, o.head, &c, &trunks) {
        Ok(Status::Created) => {}
        Ok(Status::UpToDate) => {
            return Err(spent(format!(
                "{} already held {branch} at {c} when the push ran, so another writer put it there and this push created nothing; no pull request was opened",
                s.destination
            )));
        }
        Err(e) => {
            return Err(spent(format!(
                "the push did not create {branch} ({e:#}); no pull request was opened"
            )));
        }
    }
    said.push(format!(
        "pushed: {c} to {branch} on {}, created by this push (git's porcelain `*`)",
        s.destination
    ));

    // 9
    let made = send(o.github, "POST", format!("/repos/{gr}/pulls"), pr.clone());
    let (n, link) = match made {
        Ok((st, made)) if st < 300 => (
            made["number"].as_u64().unwrap_or(0),
            made["html_url"].as_str().unwrap_or("").to_string(),
        ),
        Ok((st, made)) => {
            return Err(spent(format!(
                "this push created {branch} at {c}, and opening the pull request answered {st}: {made}"
            )));
        }
        Err(e) => {
            return Err(spent(format!(
                "this push created {branch} at {c}, and opening the pull request failed ({e:#})"
            )));
        }
    };
    Ok(Outcome {
        push: Some(argv),
        pr,
        opened: Some((n, link)),
        said,
    })
}

/// chitin#273's own parse of the block (its answer's top-level `"block"`), held to cake's parse
/// `b`: exactly the eight keys `kind` and `operation` (both `"pr-open"`), `approval`, `expires`
/// (the signed text), `repo`, `branch`, `base` and `commit`, each equal to cake's, and no other
/// key. A missing `block` refuses: chitin#273 returns one on every answer that verifies, so its
/// absence is an answer cake does not understand, and cake's own parse and equality check still
/// bind every field either way.
fn chitin_block_ok(chitin: Option<&Value>, b: &Block) -> std::result::Result<(), String> {
    let Some(c) = chitin else {
        return Err("chitin's answer carries no block (chitin#273 returns its parse of it)".into());
    };
    let Some(map) = c.as_object() else {
        return Err(format!("chitin's block is not an object: {c}"));
    };
    let want = [
        ("kind", OPERATION),
        ("operation", OPERATION),
        ("approval", b.approval.as_str()),
        ("expires", b.expires_text.as_str()),
        ("repo", b.repo.as_str()),
        ("branch", b.branch.as_str()),
        ("base", b.base.as_str()),
        ("commit", b.commit.as_str()),
    ];
    let mut differ: Vec<String> = want
        .iter()
        .filter(|(k, v)| map.get(*k).and_then(Value::as_str) != Some(*v))
        .map(|(k, _)| k.to_string())
        .collect();
    differ.extend(
        map.keys()
            .filter(|k| !want.iter().any(|(w, _)| *w == k.as_str()))
            .map(|k| format!("{k} (not a block key)")),
    );
    if differ.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "chitin's parse of the block differs from cake's in {}: {c}",
            differ.join(", ")
        ))
    }
}

/// Step 6's checks of the spend `sp` against the read-only verdict `v` and cake's block `b`.
fn spend_ok(v: &Verdict, sp: &Verdict, b: &Block) -> std::result::Result<(), String> {
    if !sp.exit_ok || !sp.ok {
        return Err(sp.reason.clone());
    }
    cake_core::chitin_ledger::require(sp.ledger.as_deref(), "spend").map_err(|e| format!("{e:#}"))?;
    chitin_block_ok(sp.block.as_ref(), b)?;
    if sp.authorizes != Some(true) {
        return Err(format!(
            "chitin's spend does not say it authorizes (authorizes is {})",
            sp.authorizes.map_or("missing".into(), |a| a.to_string())
        ));
    }
    if sp.executor.as_deref() != Some(CONSUMER) {
        return Err(format!(
            "chitin's spend names the executor {}, not {CONSUMER}",
            sp.executor.as_deref().unwrap_or("missing")
        ));
    }
    if sp.id != v.id || sp.signer != v.signer || sp.text_sha256 != v.text_sha256 {
        return Err("chitin spent a sign whose id, signer or text differs from the one verified".into());
    }
    Ok(())
}

fn send(github: &str, method: &str, path: String, body: Value) -> Result<(u16, Value)> {
    cake_gh::client::send(
        github,
        &cake_gh::Request {
            method: method.into(),
            path,
            body,
            slice: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "f4894fd7c95072518aa8a44d5a489a4d33b81536";

    fn text(fields: [&str; 7]) -> String {
        let mut t = String::from("Open the pay pull request.\n");
        t.push_str(KIND);
        for (k, v) in KEYS.iter().zip(fields) {
            t.push_str(&format!("\n{k}: {v}"));
        }
        t.push_str(&format!("\nend {KIND}"));
        t
    }

    fn good() -> [&'static str; 7] {
        ["0123456789ab", "pr-open", "empathic/clax", "refs/heads/pay", "refs/heads/main", C, "2027-01-15T08:00:00Z"]
    }

    #[test]
    fn a_good_block_reads_as_its_fields() {
        let b = parse_block(&text(good())).unwrap();
        assert_eq!(
            b,
            Block {
                approval: "0123456789ab".into(),
                repo: "empathic/clax".into(),
                branch: "refs/heads/pay".into(),
                base: "refs/heads/main".into(),
                commit: C.into(),
                expires: 1_800_000_000,
                expires_text: "2027-01-15T08:00:00Z".into(),
            }
        );
    }

    #[test]
    fn a_block_field_out_of_its_rule_is_refused() {
        let zeroes = "0".repeat(40);
        let upper = C.to_uppercase();
        for (i, bad) in [
            (0, "0123456789AB"),
            (1, "box-push"),
            (2, "empathic"),
            (2, "empathic/clax/x"),
            (3, "pay"),
            (3, "refs/heads/"),
            (3, "refs/heads/main"),
            (4, "main"),
            (5, zeroes.as_str()),
            (5, upper.as_str()),
            (5, &C[..39]),
            (6, "2027-01-15T08:00:00+00:00"),
        ] {
            let mut f = good();
            f[i] = bad;
            assert!(parse_block(&text(f)).is_err(), "{} = {bad}", KEYS[i]);
        }
        let t = text(good());
        for bad in [
            format!("{t}\n"),
            format!("see cake-land/v1\n{t}"),
            format!("see cake-box-push/v1\n{t}"),
            format!("see cake-pr-open/v0\n{t}"),
        ] {
            assert!(parse_block(&bad).is_err(), "{bad:?}");
        }
    }

    fn verdict(exit_ok: bool, ok: bool, authorizes: Option<bool>, executor: Option<&str>) -> Verdict {
        Verdict {
            exit_ok,
            ok,
            id: Some("0123456789ab".into()),
            signer: Some("bobby".into()),
            text_sha256: Some("ab".into()),
            authorizes,
            executor: executor.map(str::to_owned),
            ledger: Some(cake_core::chitin_ledger::LEDGER.into()),
            block: Some(chitin_parse()),
            reason: "r".into(),
        }
    }

    fn block() -> Block {
        parse_block(&text(good())).unwrap()
    }

    /// chitin#273's `block` for `good()`: eight keys, kind and operation both "pr-open".
    fn chitin_parse() -> Value {
        let g = good();
        json!({"kind": "pr-open", "operation": "pr-open", "approval": g[0], "expires": g[6],
               "repo": g[2], "branch": g[3], "base": g[4], "commit": g[5]})
    }

    #[test]
    fn chitins_block_passes_only_when_it_is_cakes_exactly() {
        let b = block();
        assert_eq!(chitin_block_ok(Some(&chitin_parse()), &b), Ok(()));
        assert!(chitin_block_ok(None, &b).is_err(), "no block");
        for (k, bad) in [
            ("kind", json!("land")),
            ("kind", json!("cake-pr-open/v1")),
            ("kind", json!("box-push")),
            ("operation", json!("land")),
            ("approval", json!("ba9876543210")),
            ("repo", json!("o/other")),
            ("repo", json!("Empathic/clax")),
            ("branch", json!("refs/heads/other")),
            ("branch", json!("pay")),
            ("base", json!("refs/heads/other")),
            ("commit", json!("0".repeat(39) + "1")),
            ("expires", json!("2099-01-01T00:00:00Z")),
            ("expires", json!(b.expires)),
            ("commit", Value::Null),
        ] {
            let mut c = chitin_parse();
            c[k] = bad;
            assert!(chitin_block_ok(Some(&c), &b).is_err(), "{k}: {c}");
        }
        for k in ["kind", "operation", "approval", "expires", "repo", "branch", "base", "commit"] {
            let mut c = chitin_parse();
            c.as_object_mut().unwrap().remove(k);
            assert!(chitin_block_ok(Some(&c), &b).is_err(), "no {k}");
        }
        let mut extra = chitin_parse();
        extra["subject"] = json!("git:x");
        assert!(chitin_block_ok(Some(&extra), &b).is_err(), "a ninth key");
        assert!(chitin_block_ok(Some(&json!("pr-open")), &b).is_err());
    }

    #[test]
    fn a_verdict_from_any_ledger_but_instances_v1_is_refused() {
        let v = verdict(true, true, None, None);
        for ledger in [None, Some("v0"), Some("instances/v0"), Some("")] {
            let mut sp = verdict(true, true, Some(true), Some(CONSUMER));
            sp.ledger = ledger.map(str::to_owned);
            assert!(spend_ok(&v, &sp, &block()).is_err(), "{ledger:?}");
            assert!(cake_core::chitin_ledger::require(sp.ledger.as_deref(), "spend").is_err(), "{ledger:?}");
        }
        let sp = verdict(true, true, Some(true), Some(CONSUMER));
        assert_eq!(spend_ok(&v, &sp, &block()), Ok(()));
        let mut differs = sp.clone();
        let mut c = chitin_parse();
        c["commit"] = json!("1".repeat(40));
        differs.block = Some(c);
        assert!(spend_ok(&v, &differs, &block()).is_err());
        let mut same = sp;
        same.block = Some(chitin_parse());
        assert_eq!(spend_ok(&v, &same, &block()), Ok(()));
    }

    #[test]
    fn only_a_spend_by_this_executor_that_authorizes_passes() {
        let v = verdict(true, true, None, None);
        assert!(spend_ok(&v, &verdict(true, true, Some(true), Some(CONSUMER)), &block()).is_ok());
        for sp in [
            verdict(false, false, None, None),
            verdict(true, true, None, Some(CONSUMER)),
            verdict(true, true, Some(false), Some(CONSUMER)),
            verdict(true, true, Some(true), Some("cake-box-push")),
            verdict(true, true, Some(true), None),
        ] {
            assert!(spend_ok(&v, &sp, &block()).is_err(), "{sp:?}");
        }
        let mut other = verdict(true, true, Some(true), Some(CONSUMER));
        other.text_sha256 = Some("cd".into());
        assert!(spend_ok(&v, &other, &block()).is_err());
    }
}
