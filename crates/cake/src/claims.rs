//! `cake claims`: which seat is working on which pull request, said to cake's own chitin seat.
//!
//! A seat says to `cake-claims` (chitin verifies the sender before the message reaches the inbox,
//! and chitin's policy decides which seats may speak to it):
//!
//!     claim <owner/repo>#<n> at <head> [for <N>m|<N>h]
//!     release <owner/repo>#<n>
//!
//! `cake claims serve` reads the inbox once and answers every new message on its own thread (in
//! reply to it, which is the ack), writing the lease under the sender's verified `from`. A claim
//! lapses at its expiry (default [`DEFAULT_TTL`], at most [`MAX_TTL`]), so a seat that dies
//! leaves nothing held; claiming again renews it. A row another seat holds is not taken: the
//! answer names the holder and when its claim lapses. Only the holder releases. The head is the
//! commit the claimer read, so whoever reads the lease can tell when the pull request moved on.
//!
//! The leases are `leases.json` in the state dir; `cake claims list` prints the live ones. Nothing
//! here reaches GitHub: a lease says who is on a row, it locks nothing.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// cake's chitin seat for claims.
pub const TITLE: &str = "cake-claims";
/// How long a claim holds when it names no time.
pub const DEFAULT_TTL: u64 = 2 * 3600;
/// The longest a claim may ask for.
pub const MAX_TTL: u64 = 8 * 3600;
/// At most this many live leases; a claim past it is refused.
pub const MAX_LEASES: usize = 500;

/// One seat's claim on one pull request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    /// `owner/repo`
    pub repo: String,
    pub number: u64,
    /// the head commit the claimer read
    pub head: String,
    /// the chitin seat that claimed it, as chitin verified it
    pub holder: String,
    /// unix seconds
    pub claimed_at: u64,
    /// unix seconds; past it the claim has lapsed
    pub expires_at: u64,
    /// the claim message, which the answer replied to
    pub msg_id: String,
}

#[derive(Debug, PartialEq)]
enum Word {
    Claim { repo: String, number: u64, head: String, ttl: u64 },
    Release { repo: String, number: u64 },
}

const USAGE: &str = "say `claim <owner/repo>#<n> at <head> [for <N>m|<N>h]` or `release <owner/repo>#<n>`";

fn parse(text: &str) -> Result<Word, String> {
    let w: Vec<&str> = text.split_whitespace().collect();
    let row = |s: &str| -> Result<(String, u64), String> {
        let (repo, n) = s.split_once('#').ok_or(format!("{s}: not <owner/repo>#<n>"))?;
        let ok = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        match repo.split_once('/') {
            Some((o, r)) if ok(o) && ok(r) => {}
            _ => return Err(format!("{repo}: not <owner/repo>")),
        }
        let n: u64 = n.parse().map_err(|_| format!("#{n}: not a pull request number"))?;
        Ok((repo.to_string(), n))
    };
    match w.as_slice() {
        ["claim", r, "at", head, rest @ ..] => {
            let (repo, number) = row(r)?;
            if !(7..=40).contains(&head.len()) || !head.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("{head}: not a commit id (7 to 40 hex digits)"));
            }
            let ttl = match rest {
                [] => DEFAULT_TTL,
                ["for", t] => {
                    let bad = || format!("for {t}: not <N>m or <N>h");
                    let (n, unit) = match (t.strip_suffix('m'), t.strip_suffix('h')) {
                        (Some(n), _) => (n, 60),
                        (_, Some(n)) => (n, 3600),
                        _ => return Err(bad()),
                    };
                    n.parse::<u64>().map_err(|_| bad())?.saturating_mul(unit)
                }
                _ => return Err(USAGE.to_string()),
            };
            if ttl == 0 || ttl > MAX_TTL {
                return Err(format!("a claim holds from 1m to {}h", MAX_TTL / 3600));
            }
            Ok(Word::Claim { repo, number, head: head.to_ascii_lowercase(), ttl })
        }
        ["release", r] => {
            let (repo, number) = row(r)?;
            Ok(Word::Release { repo, number })
        }
        _ => Err(USAGE.to_string()),
    }
}

/// `YYYY-MM-DDTHH:MMZ` of unix seconds.
fn when(unix: u64) -> String {
    let s = unix % 86400;
    format!("{}T{:02}:{:02}Z", cake_gh::shop::iso_day(unix), s / 3600, s % 3600 / 60)
}

fn short(head: &str) -> &str {
    &head[..head.len().min(7)]
}

/// The leases that have not lapsed at `now`.
pub fn live(leases: &[Lease], now: u64) -> Vec<Lease> {
    leases.iter().filter(|l| l.expires_at > now).cloned().collect()
}

/// Act on one message from `from` and say what was done. Lapsed leases are dropped first.
fn answer(leases: &mut Vec<Lease>, from: &str, msg_id: &str, text: &str, now: u64) -> String {
    leases.retain(|l| l.expires_at > now);
    let word = match parse(text) {
        Ok(w) => w,
        Err(e) => return format!("nothing claimed: {e}"),
    };
    match word {
        Word::Claim { repo, number, head, ttl } => {
            let held = leases.iter().position(|l| l.repo == repo && l.number == number);
            if let Some(l) = held.map(|i| &leases[i]).filter(|l| l.holder != from) {
                return format!(
                    "{repo}#{number} is {}'s (claimed at {}) until {}; not claimed",
                    l.holder,
                    short(&l.head),
                    when(l.expires_at)
                );
            }
            if held.is_none() && leases.len() >= MAX_LEASES {
                return format!("{repo}#{number}: {MAX_LEASES} claims are live already; not claimed");
            }
            let lease = Lease {
                repo: repo.clone(),
                number,
                head,
                holder: from.to_string(),
                claimed_at: now,
                expires_at: now + ttl,
                msg_id: msg_id.to_string(),
            };
            let said = format!(
                "{repo}#{number} is {from}'s at {} until {}",
                short(&lease.head),
                when(lease.expires_at)
            );
            match held {
                Some(i) => leases[i] = lease,
                None => leases.push(lease),
            }
            said
        }
        Word::Release { repo, number } => match leases.iter().position(|l| l.repo == repo && l.number == number) {
            None => format!("{repo}#{number} is not claimed; nothing to release"),
            Some(i) if leases[i].holder != from => format!(
                "{repo}#{number} is {}'s; only {} releases it, or it lapses at {}",
                leases[i].holder,
                leases[i].holder,
                when(leases[i].expires_at)
            ),
            Some(i) => {
                leases.remove(i);
                format!("{repo}#{number} released")
            }
        },
    }
}

/// The leases kept in `state` (none when there is no file yet).
pub fn load(state: &Path) -> Result<Vec<Lease>> {
    match std::fs::read_to_string(state.join("leases.json")) {
        Ok(t) => serde_json::from_str(&t).context("leases.json"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e).context("leases.json"),
    }
}

fn save(state: &Path, leases: &[Lease]) -> Result<()> {
    let tmp = state.join("leases.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(leases)? + "\n")?;
    std::fs::rename(&tmp, state.join("leases.json"))?;
    Ok(())
}

/// A test build only may run chitin by the name it was given; a release build has no pinned chitin
/// yet (chitin#273) and refuses before any process starts.
const CHITIN_TEST_BUILD: bool = cfg!(any(test, feature = "test-signers"));

/// The chitin command, or the refusal (`needs pinned chitin`); `test_build` is a parameter so the
/// gate is testable.
fn chitin_command(prog: &str, test_build: bool) -> Result<Command> {
    cake_core::pinned_tools::chitin_for_tests(prog, test_build)
}

fn chitin(state: &Path, prog: &str, args: &[&str]) -> Result<String> {
    let o = chitin_command(prog, CHITIN_TEST_BUILD)?
        .current_dir(state)
        .args(args)
        .output()
        .with_context(|| format!("run {prog}"))?;
    if !o.status.success() {
        bail!("{prog} {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Read `title`'s inbox once and answer every message not answered before (their ids are kept
/// in `state/done`), each on its own thread, then ack it. The leases are written before any
/// answer is sent, so an answer never names a lease that was not kept.
pub fn serve_once(prog: &str, title: &str, state: &Path) -> Result<()> {
    std::fs::create_dir_all(state)?;
    let done_path = state.join("done");
    let raw = chitin(state, prog, &["inbox", "--as", title, "--json"])?;
    let msgs: Vec<Value> = match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Array(a)) => a,
        _ => raw.lines().filter_map(|l| serde_json::from_str(l).ok()).collect(),
    };
    for m in msgs {
        let done = std::fs::read_to_string(&done_path).unwrap_or_default();
        let id = m["msg_id"].as_str().unwrap_or("");
        let from = m["from"].as_str().unwrap_or("");
        if id.is_empty() || from.is_empty() || done.lines().any(|l| l == id) {
            continue;
        }
        let mut leases = load(state)?;
        let reply = answer(&mut leases, from, id, m["text"].as_str().unwrap_or(""), now());
        save(state, &leases)?;
        let mut args = vec!["say", "--as", title];
        let conversation = m["conversation_id"].as_str().unwrap_or("");
        if !conversation.is_empty() {
            args.extend(["--conversation", conversation]);
        }
        args.extend(["--in-reply-to", id, from, reply.as_str()]);
        chitin(state, prog, &args)?;
        let _ = chitin(state, prog, &["ack", id, "done"]);
        std::fs::write(&done_path, format!("{done}{id}\n"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn chitin_refuses_in_a_release_build() {
        let e = super::chitin_command("chitin", false).unwrap_err().to_string();
        assert!(e.contains("needs pinned chitin"), "{e}");
        assert!(super::chitin_command("chitin", true).is_ok());
    }

    use super::*;

    const H: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_claim_is_the_senders_until_it_lapses_and_another_seat_cannot_take_it() {
        let mut l = vec![];
        let t = 1_765_650_000;
        let said = answer(&mut l, "work-desktop", "m1", &format!("claim bdelanghe/cake#7 at {H}"), t);
        assert_eq!(said, format!("bdelanghe/cake#7 is work-desktop's at 0123456 until {}", when(t + DEFAULT_TTL)));
        assert_eq!(l[0].holder, "work-desktop");
        assert_eq!(l[0].msg_id, "m1");
        let said = answer(&mut l, "work-sweep", "m2", &format!("claim bdelanghe/cake#7 at {H}"), t + 60);
        assert!(said.starts_with("bdelanghe/cake#7 is work-desktop's (claimed at 0123456) until"), "{said}");
        assert!(said.ends_with("not claimed"), "{said}");
        assert_eq!(l.len(), 1);
        // once it lapses, it is anyone's
        let said = answer(&mut l, "work-sweep", "m3", &format!("claim bdelanghe/cake#7 at {H} for 30m"), t + DEFAULT_TTL);
        assert!(said.starts_with("bdelanghe/cake#7 is work-sweep's"), "{said}");
        assert_eq!((l.len(), l[0].expires_at), (1, t + DEFAULT_TTL + 1800));
    }

    #[test]
    fn the_holder_renews_and_releases_and_no_one_else_releases() {
        let mut l = vec![];
        answer(&mut l, "a", "m1", &format!("claim o/r#1 at {}", &H[..7]), 100);
        let said = answer(&mut l, "a", "m2", "claim o/r#1 at abcdef1 for 1h", 200);
        assert!(said.contains("at abcdef1"), "{said}");
        assert_eq!((l[0].head.as_str(), l[0].expires_at), ("abcdef1", 3800));
        assert!(answer(&mut l, "b", "m3", "release o/r#1", 300).starts_with("o/r#1 is a's; only a releases it"));
        assert_eq!(answer(&mut l, "a", "m4", "release o/r#1", 400), "o/r#1 released");
        assert!(l.is_empty());
        assert_eq!(answer(&mut l, "a", "m5", "release o/r#1", 500), "o/r#1 is not claimed; nothing to release");
    }

    #[test]
    fn anything_else_is_answered_with_what_to_say() {
        let mut l = vec![];
        for bad in ["hello", "claim o/r#x at abcdef1", "claim o/r#1 at zzz", "claim or#1 at abcdef1", "claim o/r#1 at abcdef1 for 9h", "claim o/r#1 at abcdef1 for 0m", "claim o/r#1 at abcdef1 soon", "claim o/r#1 at abcdef1 for 5é"] {
            assert!(answer(&mut l, "a", "m", bad, 1).starts_with("nothing claimed: "), "{bad}");
        }
        assert!(l.is_empty());
    }

    #[test]
    fn serve_once_answers_each_message_once_on_its_thread_and_keeps_the_lease() {
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join("state");
        let log = d.path().join("said");
        let fake = d.path().join("chitin");
        let inbox = serde_json::json!([
            { "msg_id": "m1", "from": "work-desktop", "conversation_id": "c1", "text": format!("claim o/r#3 at {H}") },
            { "msg_id": "m2", "from": "work-sweep", "text": "release o/r#3" },
        ]);
        std::fs::write(d.path().join("inbox.json"), inbox.to_string()).unwrap();
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nif [ \"$1\" = inbox ]; then cat '{}'; else printf '%s|' \"$@\" >> '{}'; echo >> '{}'; fi\n",
                d.path().join("inbox.json").display(),
                log.display(),
                log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let prog = fake.to_string_lossy().to_string();
        serve_once(&prog, TITLE, &state).unwrap();
        serve_once(&prog, TITLE, &state).unwrap(); // nothing new: nothing said twice
        let said = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 4, "{said}");
        assert!(lines[0].starts_with("say|--as|cake-claims|--conversation|c1|--in-reply-to|m1|work-desktop|o/r#3 is work-desktop's at 0123456 until "), "{said}");
        assert_eq!(lines[1], "ack|m1|done|");
        assert!(lines[2].starts_with("say|--as|cake-claims|--in-reply-to|m2|work-sweep|o/r#3 is work-desktop's; only work-desktop releases it"), "{said}");
        let kept = load(&state).unwrap();
        assert_eq!((kept.len(), kept[0].holder.as_str()), (1, "work-desktop"));
    }
}
