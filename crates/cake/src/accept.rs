//! `cake land --accept-failed ci-definition --approval <chitin msg id>`: land past ONE named check
//! that fails by design (ci-definition is red on any change to `.github`), on Bobby's signed word,
//! and say so as loudly as possible (Bobby 2026-10-29: "I want the most verbose option").
//! Refused unless:
//! - the check is exactly `ci-definition`;
//! - the approval is a chitin message from `bobby`, received and verified by his key or passkey (the
//!   flow log's `verified` is `key` or `webauthn`: a socket-tier "bobby" is any local process);
//! - its text names the sha256 of the plan as approved (`serve pr --dry-run` on the same plan, wip
//!   and lock with no pins: pinning changes only the glance, not what is landed);
//! - every slice in the run is pinned and every other check of its head is green (land.rs).
//!
//! The record is printed, appended to `<state>/land-audit.jsonl`, posted as a comment on the PR
//! that lands, and carried in the squash commit's message.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

pub const ACCEPTABLE: &str = "ci-definition";

/// Whether a ruling's text is the signed-commits ruling for `repo` (`owner/name`). The text must
/// say `on <repo>` with the name ending there: a ruling `on bdelanghe/cake-shop` (or `.shop`,
/// `_x`) does not cover `bdelanghe/cake`. A `.` that ends a sentence still ends the name.
pub fn ruling_covers(text: &str, repo: &str) -> bool {
    let name_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let needle = format!("on {repo}");
    let names_repo = text.match_indices(&needle).any(|(i, _)| {
        let mut after = text[i + needle.len()..].chars();
        match after.next() {
            None => true,
            Some('.') => !after.next().is_some_and(|c| name_char(c) || c == '.'),
            Some(c) => !name_char(c),
        }
    });
    text.contains("bypass_rules") && names_repo && text.contains("required-signed-commits")
}

#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub msg_id: String,
    pub from: String,
    pub ts: String,
    pub verified: String,
    pub text: String,
}

/// The approval `id` (a full id, or a prefix of ≥8) from chitin's inbox files under `state`,
/// checked against chitin's flow log (`chitin flow --json`): received from one of `signers`,
/// verified by that signer's key or passkey.
pub fn approval(chitin: &str, state: &Path, id: &str, signers: &[&str]) -> Result<Approval> {
    if id.len() < 8 {
        bail!("--approval takes a chitin message id (at least 8 characters)");
    }
    let mut hits: Vec<Value> = vec![];
    for e in std::fs::read_dir(state.join("inbox"))
        .with_context(|| format!("read {}/inbox", state.display()))?
    {
        let p = e?.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        for l in std::fs::read_to_string(&p)?.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(l)
                && v["msg_id"].as_str().is_some_and(|m| m.starts_with(id))
                && v["text"].is_string()
            {
                hits.push(v);
            }
        }
    }
    let ids: std::collections::BTreeSet<&str> =
        hits.iter().filter_map(|v| v["msg_id"].as_str()).collect();
    if ids.len() != 1 {
        bail!(
            "approval {id}: {} messages match in chitin's inboxes; give the full id",
            ids.len()
        );
    }
    let m = &hits[0];
    let msg_id = m["msg_id"].as_str().unwrap_or("").to_string();
    // The flow log verifies a message id, not its words, and the words are read from the inbox
    // files. If two inbox lines carry that id and do not say the same thing from the same sender,
    // nothing here can tell which one the signer's key covered: refuse, never pick one.
    if hits
        .iter()
        .any(|h| h["text"] != m["text"] || h["from"] != m["from"])
    {
        bail!(
            "approval {msg_id}: chitin's inboxes hold {} lines with this id that differ in text or sender; which one was signed cannot be told, so nothing lands on it",
            hits.len()
        );
    }
    let ts = m["ts"].as_str().unwrap_or("").to_string();
    let since = ts.get(..16).map(|t| format!("{t}:00Z")).unwrap_or_default();
    let o = Command::new(chitin)
        .args(["flow", "--since", &since, "--json"])
        .env("CHITIN_STATE_DIR", state)
        .output()
        .with_context(|| format!("run {chitin} flow"))?;
    if !o.status.success() {
        bail!("chitin flow: {}", String::from_utf8_lossy(&o.stderr).trim());
    }
    let row = String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|r| {
            r["msg_id"] == msg_id.as_str()
                && r["side"] == "received"
                && r["from"].as_str().is_some_and(|f| signers.contains(&f))
                && r["outcome"] == "written"
                && matches!(r["verified"].as_str(), Some("key" | "webauthn"))
        });
    let Some(row) = row else {
        bail!(
            "approval {msg_id}: chitin's flow log has no receipt of it from {} verified by their key or passkey; nothing lands",
            signers.join(" or ")
        );
    };
    // the words must be the verified sender's: an inbox line under another name is not what the
    // flow log's receipt is of
    if m["from"] != row["from"] {
        bail!(
            "approval {msg_id}: the inbox line is from {}, the verified receipt from {}; nothing lands",
            m["from"], row["from"]
        );
    }
    Ok(Approval {
        msg_id,
        from: row["from"].as_str().unwrap_or("").into(),
        ts,
        verified: row["verified"].as_str().unwrap_or("").into(),
        text: m["text"].as_str().unwrap_or("").into(),
    })
}

/// The void list at `path`. The list is what takes an approval back, so one that cannot be read
/// voids nothing it should: it is an error (no approval is taken), never an empty list. That is a
/// file that is there but unreadable (permissions, a directory, not UTF-8), and a missing file
/// when the path was `named` (`CAKE_VOID_APPROVALS`: a mistyped path must not pass for "nothing
/// is void"). Only the default path may be absent: no list was ever written.
pub fn void_list(path: &str, named: bool) -> Result<String> {
    match std::fs::read(path) {
        Ok(b) => String::from_utf8(b).map_err(|_| {
            anyhow::anyhow!(
                "the void list {path} is not UTF-8, so it cannot be checked; no approval is taken until it reads"
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !named => Ok(String::new()),
        Err(e) => bail!(
            "the void list {path} cannot be read ({e}), so it cannot be checked; no approval is taken until it reads"
        ),
    }
}

/// Refuse `id` when a line of the void list `void` (read from `path`; one id prefix of ≥8 per
/// line, `#` comments) names it, either way round: a prefix given on the command line or a full id.
pub fn not_void(void: &str, path: &str, id: &str) -> Result<()> {
    for line in void.lines() {
        let v = line.split('#').next().unwrap_or("").trim();
        if v.len() >= 8 && id.len() >= 8 && (id.starts_with(v) || v.starts_with(id)) {
            bail!(
                "approval {id} is void ({path}: {}); nothing lands on it",
                line.trim()
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct SliceRecord {
    pub slice: String,
    pub pr: Option<u64>,
    pub head_sha: String,
    pub checks: Vec<cake_gh::land::Run>,
}

/// One line of `land-audit.jsonl` per merge call (`cake land --apply`), landed or not: Pace reads
/// stacks that needed more than one merge, refusals and their reasons, and signature → merge time.
#[derive(Debug, Clone, Serialize)]
pub struct Record {
    pub at: String,
    pub repo: String,
    /// the native Stack the landing PR is in, if any
    pub stack: Option<u64>,
    /// this merge call's place in the run (1 = the first; a run past a failed check merges one
    /// PR at a time from the bottom)
    pub merge_index: usize,
    /// `merged`, `failed` or `refused` (with `reason`), or null on a dry run
    pub status: Option<String>,
    pub reason: Option<String>,
    /// the landing PR's `merged_at`, read back after the merge (GitHub's clock)
    pub merged_at: Option<String>,
    pub plan_sha256: Option<String>,
    pub accepted_failed: Option<String>,
    pub approval: Option<Approval>,
    /// the standing ruling under which an all-green landing passed the rules for unsigned PR
    /// commits only (bdelanghe/home), when it did
    pub signatures_ruling: Option<Approval>,
    /// Bobby's own signature over exactly this merge (repo, PR, head sha, method), obtained and
    /// verified by cake itself (crates/cake-sign): required on `empathic/*`. Its evidence is
    /// enough to verify it again from this line with his public key alone
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_signature: Option<cake_sign::Proof>,
    /// set when a signed landing merged and the pull request's base, read back after the merge,
    /// is not the base the signature names
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub off_signed_base: Option<String>,
    /// set when a signed landing merged and the pull request could not be read back afterwards,
    /// so its base was not checked against the signature's: not known, which is not "off"
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub signed_base_unchecked: Option<String>,
    /// what the landing touches by approvers.rs class, and so who had to approve it
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub classes: Vec<crate::approvers::Hit>,
    pub slices: Vec<SliceRecord>,
    pub landing_pr: Option<u64>,
    pub applied: bool,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub result: Value,
}

impl Record {
    /// The record as markdown (the PR comment, the printed text).
    pub fn markdown(&self) -> String {
        let (Some(accepted), Some(approval), Some(plan)) =
            (&self.accepted_failed, &self.approval, &self.plan_sha256)
        else {
            return format!(
                "cake land: #{} in {}",
                self.landing_pr.unwrap_or(0),
                self.repo
            );
        };
        let mut s = format!(
            "**cake land: landing past a failed `{}`, on Bobby's signed approval**\n\n\
             - repo: `{}`\n- plan sha256 (as approved, before pins): `{}`\n\
             - approval: chitin `{}` from `{}`, verified by `{}`, at {}\n  > {}\n\n",
            accepted,
            self.repo,
            plan,
            approval.msg_id,
            approval.from,
            approval.verified,
            approval.ts,
            approval.text.replace('\n', "\n  > ")
        );
        for sl in &self.slices {
            s += &format!(
                "- slice `{}` (#{}), head `{}`:\n",
                sl.slice,
                sl.pr.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                sl.head_sha
            );
            for r in &sl.checks {
                let mark = if r.name == *accepted {
                    "ACCEPTED AS FAILED"
                } else {
                    "green"
                };
                s += &format!(
                    "  - `{}`: {} / {} ({mark}) {}\n",
                    r.name, r.status, r.conclusion, r.url
                );
            }
        }
        s
    }

    /// The squash commit's extra message: the same record, short. None beside `typed` words: this is
    /// not checked text, and stays in the audit log.
    pub fn commit_message(&self, typed: bool) -> Option<String> {
        if typed {
            return None;
        }
        if self.accepted_failed.is_none()
            && let (Some(ap), Some(plan), false) =
                (&self.approval, &self.plan_sha256, self.classes.is_empty())
        {
            let mut cs: Vec<&str> = self.classes.iter().map(|h| h.class.name()).collect();
            cs.dedup();
            return Some(format!(
                "Landed by cake land on {}'s approval chitin {} (verified by {}) for {}, plan sha256 {plan}. Audit: <cake state>/land-audit.jsonl.",
                ap.from,
                ap.msg_id,
                ap.verified,
                cs.join(", ")
            ));
        }
        let (a, ap, plan) = (
            self.accepted_failed.as_ref()?,
            self.approval.as_ref()?,
            self.plan_sha256.as_ref()?,
        );
        Some(format!(
            "Landed by cake land past a failed `{a}` (by design on .github changes), on Bobby's approval chitin {} (verified by {}), plan sha256 {plan}. Audit: <cake state>/land-audit.jsonl.",
            ap.msg_id, ap.verified
        ))
    }
}

pub fn append_audit(state: &Path, r: &Record) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(state)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("land-audit.jsonl"))?;
    writeln!(f, "{}", serde_json::to_string(r)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// chitin's inbox (one message) and a stand-in `chitin flow` printing `flow` rows.
    fn world(text: &str, verified: &str) -> (tempfile::TempDir, String) {
        world_from("bobby", text, verified)
    }

    fn world_from(from: &str, text: &str, verified: &str) -> (tempfile::TempDir, String) {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("inbox")).unwrap();
        let m = serde_json::json!({"ts": "2026-10-29T15:45:32.342Z", "msg_id": "257512d8-2fb3-48a5-832e-f5ce751ce04c", "from": from, "to": "personal-super-human", "text": text});
        std::fs::write(
            d.path().join("inbox/personal-super-human.jsonl"),
            format!("{m}\n"),
        )
        .unwrap();
        let row = serde_json::json!({"side": "received", "op": "say", "msg_id": "257512d8-2fb3-48a5-832e-f5ce751ce04c", "from": from, "outcome": "written", "verified": verified});
        let chitin = d.path().join("chitin");
        std::fs::write(&chitin, format!("#!/bin/sh\necho '{row}'\n")).unwrap();
        std::fs::set_permissions(&chitin, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Executing a script this thread just wrote fails with ETXTBSY ("Text file busy") while
        // another test's fork, running at the same moment, still holds a copy of the write
        // descriptor (the child has not yet exec'd and dropped it). Wait that out here, once the
        // file has run, no later fork can carry its write descriptor, so `approval` never sees it.
        for _ in 0..200 {
            match Command::new(&chitin).output() {
                Err(e) if e.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                _ => break,
            }
        }
        let c = chitin.to_string_lossy().to_string();
        (d, c)
    }

    #[test]
    fn the_approval_note_stays_out_of_a_commit_with_typed_words() {
        let approval = Approval { msg_id: "257512d8".into(), from: "bobby".into(), ts: "".into(), verified: "key".into(), text: "".into() };
        let r = Record {
            at: "".into(), repo: "o/r".into(), stack: None, merge_index: 1, status: None, reason: None, merged_at: None,
            plan_sha256: Some("abc".into()), accepted_failed: Some(ACCEPTABLE.into()), approval: Some(approval),
            signatures_ruling: None, merge_signature: None, off_signed_base: None, signed_base_unchecked: None,
            classes: vec![], slices: vec![], landing_pr: None, applied: true, result: Value::Null,
        };
        assert!(r.commit_message(false).unwrap().contains("chitin 257512d8"));
        assert_eq!(r.commit_message(true), None);
    }

    #[test]
    fn a_key_verified_approval_is_found_by_its_prefix() {
        let (d, chitin) = world("Approved (Bobby): plan sha256 abc", "key");
        let a = approval(&chitin, d.path(), "257512d8", &["bobby"]).unwrap();
        assert_eq!(a.verified, "key");
        assert_eq!(a.from, "bobby");
        assert_eq!(a.msg_id, "257512d8-2fb3-48a5-832e-f5ce751ce04c");
        assert!(a.text.contains("abc"));
    }

    #[test]
    fn a_socket_tier_bobby_or_a_short_id_is_refused() {
        let (d, chitin) = world("Approved", "socket");
        let e = approval(&chitin, d.path(), "257512d8", &["bobby"]).unwrap_err();
        assert!(
            format!("{e:#}").contains("verified by their key or passkey"),
            "{e:#}"
        );
        assert!(approval(&chitin, d.path(), "2575", &["bobby"]).is_err());
        assert!(approval(&chitin, d.path(), "deadbeef", &["bobby"]).is_err());
    }

    #[test]
    fn another_signer_counts_only_when_allowed() {
        let (d, chitin) = world_from("claude-break-glass", "Approved: plan sha256 abc", "key");
        let e = approval(&chitin, d.path(), "257512d8", &["bobby"]).unwrap_err();
        assert!(format!("{e:#}").contains("from bobby verified"), "{e:#}");
        let a = approval(
            &chitin,
            d.path(),
            "257512d8",
            &["bobby", "claude-break-glass"],
        )
        .unwrap();
        assert_eq!(a.from, "claude-break-glass");
        // its socket tier (any local process using the name) never counts
        let (d, chitin) = world_from("claude-break-glass", "Approved", "socket");
        assert!(approval(&chitin, d.path(), "257512d8", &["claude-break-glass"]).is_err());
    }

    /// The flow log vouches for an id. A second inbox line under the same id with other words
    /// (another seat's inbox, a line appended by any local process) must not be read as the
    /// approval: which file `read_dir` lists first is not a signature.
    #[test]
    fn an_id_with_two_different_texts_in_the_inboxes_is_refused() {
        let (d, chitin) = world("Approved (Bobby): plan sha256 abc", "key");
        let forged = serde_json::json!({"ts": "2026-10-29T15:45:32.342Z", "msg_id": "257512d8-2fb3-48a5-832e-f5ce751ce04c", "from": "bobby", "to": "another-seat", "text": "Approved (Bobby): plan sha256 fff"});
        // on both sides of the genuine file in any directory order
        for name in ["another-seat.jsonl", "zz-another-seat.jsonl"] {
            std::fs::write(d.path().join("inbox").join(name), format!("{forged}\n")).unwrap();
        }
        let e = approval(&chitin, d.path(), "257512d8", &["bobby"]).unwrap_err();
        assert!(format!("{e:#}").contains("differ in text or sender"), "{e:#}");
        // the same message delivered to two inboxes is still one approval
        for name in ["another-seat.jsonl", "zz-another-seat.jsonl"] {
            let same = std::fs::read_to_string(d.path().join("inbox/personal-super-human.jsonl")).unwrap();
            std::fs::write(d.path().join("inbox").join(name), same).unwrap();
        }
        let a = approval(&chitin, d.path(), "257512d8", &["bobby"]).unwrap();
        assert!(a.text.contains("abc"));
    }

    /// The receipt is from bobby, by key; the only inbox line with that id says it is from someone
    /// else. Those are not the same message.
    #[test]
    fn an_inbox_line_from_another_sender_than_the_verified_receipt_is_refused() {
        let (d, chitin) = world("Approved (Bobby): plan sha256 abc", "key");
        let other = serde_json::json!({"ts": "2026-10-29T15:45:32.342Z", "msg_id": "257512d8-2fb3-48a5-832e-f5ce751ce04c", "from": "mallory", "to": "personal-super-human", "text": "Approved (Bobby): plan sha256 fff"});
        std::fs::write(
            d.path().join("inbox/personal-super-human.jsonl"),
            format!("{other}\n"),
        )
        .unwrap();
        let e = approval(&chitin, d.path(), "257512d8", &["bobby"]).unwrap_err();
        assert!(format!("{e:#}").contains("the inbox line is from"), "{e:#}");
    }

    #[test]
    fn a_void_list_that_cannot_be_read_is_an_error_never_an_empty_list() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n).to_string_lossy().to_string();
        // only the default path may be absent
        assert_eq!(void_list(&p("absent"), false).unwrap(), "");
        assert!(void_list(&p("absent"), true).is_err());
        std::fs::write(p("list"), "dbf8e721  # by mistake\n").unwrap();
        assert!(void_list(&p("list"), true).unwrap().contains("dbf8e721"));
        // one byte that is not UTF-8 (a pasted Latin-1 character) must not empty the list
        std::fs::write(p("latin1"), b"dbf8e721  # approuv\xe9 par erreur\n").unwrap();
        for named in [true, false] {
            let e = void_list(&p("latin1"), named).unwrap_err();
            assert!(format!("{e:#}").contains("not UTF-8"), "{e:#}");
            assert!(void_list(&d.path().to_string_lossy(), named).is_err(), "a directory");
        }
    }

    #[test]
    fn a_void_approval_is_refused_by_prefix_or_full_id() {
        let void = "# void\ndbf8e721  # approved by mistake\n";
        assert!(not_void(void, "V", "dbf8e721ccfb").is_err());
        assert!(not_void(void, "V", "dbf8e721").is_err());
        assert!(not_void(void, "V", "2c0e49dd4d17").is_ok());
        assert!(not_void("", "V", "dbf8e721").is_ok());
    }

    #[test]
    fn a_ruling_covers_only_the_repo_it_names() {
        let t = |repo: &str| {
            format!("ruling: bypass_rules on {repo} for required-signed-commits only")
        };
        assert!(ruling_covers(&t("bdelanghe/cake"), "bdelanghe/cake"));
        assert!(ruling_covers(
            "bypass_rules for required-signed-commits on bdelanghe/cake.",
            "bdelanghe/cake"
        ));
        assert!(ruling_covers(
            "bypass_rules for required-signed-commits on bdelanghe/cake, all green",
            "bdelanghe/cake"
        ));
        // a ruling for a repo whose name starts with this one's covers nothing here
        assert!(!ruling_covers(&t("bdelanghe/cake-shop"), "bdelanghe/cake"));
        assert!(!ruling_covers(&t("bdelanghe/cake.shop"), "bdelanghe/cake"));
        assert!(!ruling_covers(&t("bdelanghe/cake_x"), "bdelanghe/cake"));
        // nor one missing a phrase
        assert!(!ruling_covers(
            "on bdelanghe/cake: required-signed-commits",
            "bdelanghe/cake"
        ));
    }
}
