//! signed-serve under a standing delegation (cake-sign `delegation`; docs/signing.md, "Standing
//! delegation"). An order from a sender `senders` does not list is answered here instead of being
//! acked unread, when the delegation in the state dir names that sender:
//!
//! 1. the delegation counts (signed by the root, in date, not before the floor, not revoked),
//!    names the sender and covers the repository, and the order is a serve order (one slice or a
//!    whole plan: never a stand order) or an up-to-main order, which is admitted only when the
//!    delegation covers the repository of every cake it names;
//! 2. the order's scope is computed exactly as for Bobby's order (the same dry run and dry bake),
//!    and the hash the order names must be the one computed, so the acts checked are the ones the
//!    hash covers;
//! 3. every act is sorted by the matcher that writes the signer's `#` lines (`effect_acts`), and
//!    must be one the delegation names;
//! 4. one receipt line is appended to `delegated.jsonl` (and synced) before anything is sent; if it
//!    cannot be written nothing is sent;
//! 5. only with `--apply-delegated` is the order then carried out, on Bobby's own path, which
//!    computes the hash again and refuses a change since step 2. Without it nothing is sent and
//!    the sender is told to queue the order for bobby, as before.
//!
//! An order outside the delegation is refused with the reason, and the sender queues it for bobby.
//! A chitin text `cake revoke delegation <id>` from any verified sender adds the id to the revoked
//! list: revoking narrows, so it needs no signature.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use cake_sign::delegation::{self, Act, Delegation};
use serde_json::json;

use super::{Order, Targets, plan_acts, plan_scope, serve_order, slice_acts, slice_order_hash, slice_scope};

/// Where the delegation, the revoked ids and the receipts are, and whether a covered order is
/// carried out.
#[derive(Clone, Debug)]
pub struct Delegated {
    pub file: PathBuf,
    pub revoked: PathBuf,
    pub receipts: PathBuf,
    /// carry out an order the delegation covers (`--apply-delegated`); off, the check runs, a
    /// receipt is written and nothing is sent
    pub apply: bool,
}

/// How one delegated order was decided, before anything is sent.
#[derive(Debug, PartialEq)]
pub enum Decision {
    /// outside the delegation, or not checkable: the reason
    Outside(String),
    /// inside it: the acts carrying it out does
    Covered(Vec<Act>),
}

/// Step 1: the delegation counts at `now` against `root` and `floor`, names `from`, covers the
/// order's repository, and the order is a serve order. An up-to-main order names cakes, not a
/// repository: it is admitted only when the delegation covers the repository of every cake it
/// names, as `up_to_main` (the targets file's `[up_to_main]` table) resolves them.
#[allow(clippy::too_many_arguments)]
pub fn admits(
    d: &Delegation,
    root: &str,
    now: u64,
    floor: u64,
    revoked: &[String],
    from: &str,
    o: &Order,
    up_to_main: Option<&super::up_to_main::UpToMain>,
) -> Result<()> {
    if o.bobbys_own().is_some() {
        bail!("a stand order is bobby's own, never delegated");
    }
    d.verify(root, now, floor, revoked)?;
    if let Order::UpToMain { names } = o {
        if !d.from.iter().any(|s| s == from) {
            bail!("the delegation does not name {from}");
        }
        for repo in super::up_to_main::repos(up_to_main, names)? {
            d.covers(from, &repo)?;
        }
        return Ok(());
    }
    d.covers(from, o.repo())
}

impl Delegated {
    /// The files in signed-serve's state dir.
    pub fn under(state: &Path, apply: bool) -> Delegated {
        Delegated {
            file: delegation::file(state),
            revoked: delegation::revoked_file(state),
            receipts: delegation::receipts_file(state),
            apply,
        }
    }

    /// The reply to `cake revoke delegation <id>`, from anyone; `None` for any other text.
    pub fn revoke_reply(&self, text: &str) -> Option<String> {
        let id = delegation::revoke_order(text)?;
        Some(match delegation::revoke(&self.revoked, id) {
            Ok(()) => format!("delegation {id} is revoked: no order is carried out under it again"),
            Err(e) => format!("delegation {id} was not revoked: {e:#}"),
        })
    }

    fn receipt(&self, line: serde_json::Value) -> Result<()> {
        if let Some(p) = self.receipts.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.receipts)?;
        // redacted: a persisted receipt never holds a URL's userinfo
        let line = cake_core::seal::redacted_json(&line);
        f.write_all(format!("{line}\n").as_bytes())?;
        f.sync_all()?;
        Ok(())
    }

    /// The replies to an order from `from`, a sender `senders` does not list. Empty (acked unread,
    /// as before) when there is no delegation or it does not name `from`.
    #[allow(clippy::too_many_arguments)]
    pub fn consider(
        &self,
        cake: &str,
        targets: &Targets,
        state: &Path,
        msg_id: &str,
        from: &str,
        text: &str,
        o: &Order,
        plans: &crate::signed_plan::Plans,
    ) -> Vec<String> {
        let Some(d) = delegation::read(&self.file) else {
            return vec![];
        };
        if !d.from.iter().any(|s| s == from) {
            return vec![];
        }
        let (id, repo) = (d.id(), o.repo().to_string());
        let decision = match admits(
            &d,
            &cake_sign::root_spki(),
            cake_sign::now(),
            delegation::delegation_not_before(),
            &delegation::revoked(&self.revoked),
            from,
            o,
            targets.up_to_main.as_ref(),
        ) {
            Err(e) => Decision::Outside(format!("{e:#}")),
            Ok(()) => match scope_acts(cake, targets, o, plans) {
                Err(e) => Decision::Outside(format!("{e:#}")),
                Ok(acts) => match d.allows(&acts) {
                    Err(e) => Decision::Outside(format!("{e:#}")),
                    Ok(()) => Decision::Covered(acts),
                },
            },
        };
        let names = |acts: &[Act]| acts.iter().map(|a| a.name()).collect::<Vec<_>>();
        let now = cake_sign::now();
        let line = |decision: &str, reason: &str, acts: &[Act], phase: &str| {
            json!({
                "time": now,
                "at": format!("{} UTC", cake_sign::stamp(now)),
                "msg_id": msg_id,
                "from": from,
                "order": text,
                "repo": repo,
                "delegation": id,
                "decision": decision,
                "reason": reason,
                "acts": names(acts),
                "phase": phase,
            })
        };
        match decision {
            Decision::Outside(why) => {
                let _ = self.receipt(line("outside", &why, &[], "decided"));
                vec![format!(
                    "{repo}: nothing was sent: outside delegation {id}: {why}; queue it for bobby"
                )]
            }
            Decision::Covered(acts) if !self.apply => {
                let _ = self.receipt(line("would-carry-out", "dry: no --apply-delegated", &acts, "decided"));
                vec![format!(
                    "{repo}: nothing was sent: delegation {id} covers it, but delegated orders are dry here (no --apply-delegated); queue it for bobby"
                )]
            }
            Decision::Covered(acts) => {
                if let Err(e) = self.receipt(line("carry-out", "", &acts, "attempt")) {
                    return vec![format!(
                        "{repo}: nothing was sent: the delegation receipt could not be written ({e:#})"
                    )];
                }
                let replies = serve_order(cake, targets, state, msg_id, o, from, plans);
                let _ = self.receipt(line("carried-out", &replies.join(" | "), &acts, "result"));
                replies
            }
        }
    }
}

/// Steps 2 and 3: the order's scope, held to the hash it names, and every act it does.
fn scope_acts(cake: &str, targets: &Targets, o: &Order, plans: &crate::signed_plan::Plans) -> Result<Vec<Act>> {
    // an up-to-main order only starts the deploy pipeline, whose run opens pull requests: delegated
    // as opening them, like a serve order. Removing this arm makes it "never delegated" again.
    if matches!(o, Order::UpToMain { .. }) {
        return Ok(vec![Act::OpenPrs]);
    }
    let Some(t) = targets.targets.iter().find(|t| t.repo == o.repo()) else {
        bail!("{}: not a cake-serve target", o.repo());
    };
    let at = crate::signed_plan::at_order(t, o.wip(), plans)?;
    let t = at.as_ref().unwrap_or(t);
    match o {
        Order::Slice { repo, slice, plan_sha256, .. } => {
            let b = slice_scope(cake, t, repo, slice)?;
            let computed = slice_order_hash(&b);
            if &computed != plan_sha256 {
                bail!("the order names hash {plan_sha256} and {slice} is now {computed}");
            }
            Ok(slice_acts(&b))
        }
        Order::Plan { repo, slices, plan_sha256, .. } => {
            let s = plan_scope(cake, t, repo)?;
            if s.branches.len() != *slices || &s.order_sha256 != plan_sha256 {
                bail!(
                    "the order names {slices} slices and hash {plan_sha256}; the plan is now {} slices and {}",
                    s.branches.len(),
                    s.order_sha256
                );
            }
            Ok(plan_acts(&s))
        }
        Order::Stand { .. } | Order::StandPush { .. } => {
            bail!("a stand order is bobby's own, never delegated")
        }
        Order::UpToMain { .. } => bail!("an up-to-main order is never delegated"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice() -> Order {
        Order::Slice {
            repo: "empathic/clax".into(),
            slice: "pr/1".into(),
            wip: None,
            plan_sha256: "a".repeat(64),
        }
    }

    fn proposal() -> Delegation {
        delegation::propose(
            &["work-break-glass".to_string()],
            &["empathic".to_string()],
            &Act::DELEGABLE,
            delegation::DELEGATION_NOT_BEFORE,
            30,
        )
        .unwrap()
    }

    #[test]
    fn an_unsigned_delegation_admits_nothing() {
        let d = proposal();
        let e = admits(&d, cake_sign::BOBBY_SPKI, d.issued + 10, delegation::DELEGATION_NOT_BEFORE, &[], "work-break-glass", &slice(), None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not signed"), "{e}");
    }

    #[test]
    fn a_stand_order_is_never_delegated() {
        let stand = Order::Stand {
            repo: "empathic/clax".into(),
            branch: "feature".into(),
            old: "1".repeat(40),
            new: "2".repeat(40),
        };
        let e = admits(&proposal(), cake_sign::BOBBY_SPKI, 0, 0, &[], "work-break-glass", &stand, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("never delegated"), "{e}");
    }

    #[cfg(feature = "test-signers")]
    #[test]
    fn a_signed_delegation_admits_its_seats_in_its_repositories_until_revoked() {
        const ROOT: [u8; 32] = [7; 32];
        let root = cake_sign::testkey::spki(&ROOT);
        let mut d = proposal();
        d.nonce = "000102030405060708090a0b0c0d0e0f".into();
        let (bytes, _) = cake_sign::se_input_to(delegation::DELEGATION_RECIPIENT, &d.text(), &d.nonce);
        d.sig = cake_sign::testkey::sign(&ROOT, bytes.as_bytes());
        let now = d.issued + 10;
        let floor = delegation::DELEGATION_NOT_BEFORE;
        admits(&d, &root, now, floor, &[], "work-break-glass", &slice(), None).unwrap();
        assert!(admits(&d, &root, now, floor, &[], "personal-desktop", &slice(), None).is_err());
        let home = Order::Slice {
            repo: "bdelanghe/home".into(),
            slice: "pr/1".into(),
            wip: None,
            plan_sha256: "a".repeat(64),
        };
        assert!(admits(&d, &root, now, floor, &[], "work-break-glass", &home, None).is_err());
        assert!(admits(&d, &root, now, floor, &[d.id()], "work-break-glass", &slice(), None).is_err());
        assert!(admits(&d, &root, d.expires, floor, &[], "work-break-glass", &slice(), None).is_err());

        // an up-to-main order: every cake it names must be in a repository the delegation covers
        let dir = tempfile::tempdir().unwrap();
        let pipeline = serde_json::json!({"cakes": [
            {"repo": "empathic/clax", "pin": "clax"},
            {"repo": "empathic/facto", "pin": null},
            {"repo": "bdelanghe/home", "pin": null},
        ]});
        std::fs::write(dir.path().join("pipeline.json"), pipeline.to_string()).unwrap();
        let cfg = super::super::up_to_main::UpToMain {
            trigger: dir.path().join("trigger"),
            pipeline: dir.path().join("pipeline.json"),
        };
        let up = |names: &[&str]| Order::UpToMain {
            names: names.iter().map(|n| n.to_string()).collect(),
        };
        admits(&d, &root, now, floor, &[], "work-break-glass", &up(&["clax", "facto"]), Some(&cfg)).unwrap();
        // one cake outside the delegation's repositories refuses the whole order
        let e = admits(&d, &root, now, floor, &[], "work-break-glass", &up(&["clax", "home"]), Some(&cfg));
        assert!(e.is_err(), "{e:?}");
        // a name the pipeline does not know has no repository to cover
        let e = admits(&d, &root, now, floor, &[], "work-break-glass", &up(&["planar"]), Some(&cfg))
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a cake of the pipeline"), "{e}");
        // with no [up_to_main] table nothing resolves, so nothing is admitted
        assert!(admits(&d, &root, now, floor, &[], "work-break-glass", &up(&["clax"]), None).is_err());
        assert!(admits(&d, &root, now, floor, &[], "personal-desktop", &up(&["clax"]), Some(&cfg)).is_err());
    }

    #[test]
    fn revoking_by_message_writes_the_id_and_any_other_text_is_not_a_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let g = Delegated::under(dir.path(), false);
        assert_eq!(g.revoke_reply("cake serve empathic/clax pr/1 plan x"), None);
        let r = g.revoke_reply("cake revoke delegation 0123456789abcdef").unwrap();
        assert!(r.contains("is revoked"), "{r}");
        assert_eq!(delegation::revoked(&g.revoked), vec!["0123456789abcdef".to_string()]);
    }
}
