//! What `cake queue drain` decides, with no git and no network: the order it works in, and what
//! it does with one queued head.
//!
//! The drain moves a queued head to its branch on GitHub. It answers **may** for one Operation,
//! "push a queued head", on the Resource "a branch on origin":
//!
//! - It works in the order it is given, one `<lane>/<topic>` a line. A queued ref the order does
//!   not name is not pushed.
//! - It never moves a pinned head ([`crate::pinned_head`]): one that an intent or a Codex verdict
//!   names. Only the lander moves such a head. That is `held`.
//! - It pushes a new branch or a fast-forward, and nothing else. A queued head that is not a
//!   fast-forward of origin's is `refused` back to its lane: never forced, and never with a lease.
//! - When it cannot tell whether a head is a fast-forward, that is an error, not an answer.

use crate::queue::{parse, Queued, QUEUE};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Reads the order: one `<lane>/<topic>` a line, in the order the drain works. Blank lines and
/// `#` lines are skipped. A line that is no queue name, or a name given twice, is an error.
pub fn order(text: &str) -> Result<Vec<Queued>, String> {
    let mut out: Vec<Queued> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let q = parse(&format!("{QUEUE}{line}"))
            .map_err(|why| format!("line {} of the order, `{line}`: {why}", i + 1))?;
        if out.contains(&q) {
            return Err(format!("line {} of the order names `{line}` twice", i + 1));
        }
        out.push(q);
    }
    Ok(out)
}

/// What the drain does with one name of the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    /// A new branch or a fast-forward: pushed, plainly.
    Push,
    /// Origin already holds the queued head.
    Current,
    /// Origin's head is pinned. Only the lander moves it.
    Held,
    /// Not a fast-forward of origin's head. It goes back to its lane.
    Refused,
    /// The order names it and the queue holds no such ref.
    Absent,
}

impl Step {
    /// The word the log and the listing use.
    pub fn text(self) -> &'static str {
        match self {
            Step::Push => "pushed",
            Step::Current => "current",
            Step::Held => "held",
            Step::Refused => "refused",
            Step::Absent => "absent",
        }
    }
}

/// One decision, and why when it is not a plain push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub step: Step,
    pub why: Option<String>,
}

/// Decides one name. `queued` is the queue's head for it, `there` is origin's head for its
/// branch, `pins` says what pins origin's head (empty: nothing does), and `ancestor` is whether
/// origin's head is an ancestor of the queued one: `None` when that could not be told.
///
/// The pin is checked before the fast-forward: a pinned head is held whatever is queued.
pub fn decide(
    queued: Option<&str>,
    there: Option<&str>,
    pins: &[String],
    ancestor: Option<bool>,
) -> Result<Decision, String> {
    let Some(queued) = queued else {
        return Ok(Decision {
            step: Step::Absent,
            why: Some("the order names it, and the queue holds no such ref".to_string()),
        });
    };
    let Some(there) = there else {
        // no branch on origin: a new branch, and nothing there to pin
        return Ok(Decision {
            step: Step::Push,
            why: None,
        });
    };
    if there == queued {
        return Ok(Decision {
            step: Step::Current,
            why: None,
        });
    }
    if !pins.is_empty() {
        return Ok(Decision {
            step: Step::Held,
            why: Some(format!(
                "origin's head {there} is pinned ({}); only the lander moves it",
                pins.join("; ")
            )),
        });
    }
    match ancestor {
        Some(true) => Ok(Decision {
            step: Step::Push,
            why: None,
        }),
        Some(false) => Ok(Decision {
            step: Step::Refused,
            why: Some(format!(
                "{queued} is not a fast-forward of origin's {there}; nothing is forced"
            )),
        }),
        None => Err(format!(
            "cannot tell whether {queued} is a fast-forward of origin's {there} (the clone may not hold it: fetch origin); nothing was sent"
        )),
    }
}

/// The drain's lock for one repository: a file made only if it is not there, and removed when
/// this value is dropped. Nothing is written to it. One drain moves one repository at a time.
#[derive(Debug)]
pub struct Lock(PathBuf);

impl Lock {
    /// Takes the lock in `dir`, or says who may hold it.
    pub fn take(dir: &Path) -> Result<Lock> {
        let file = dir.join("drain.lock");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .with_context(|| {
                format!(
                    "another drain holds {} (or one died and left it: check, then remove it); nothing was sent",
                    file.display()
                )
            })?;
        Ok(Lock(file))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";

    #[test]
    fn the_order_is_read_in_order_and_a_bad_or_doubled_line_is_an_error() {
        let got = order("# first\ncake/fix-one\n\n home/feat/two \n").unwrap();
        let names: Vec<String> = got.iter().map(|q| format!("{}/{}", q.lane, q.topic)).collect();
        assert_eq!(names, ["cake/fix-one", "home/feat/two"]);
        assert!(order("cake/a\ncake/a\n").unwrap_err().contains("twice"));
        assert!(order("no-topic\n").is_err());
        assert!(order("").unwrap().is_empty());
    }

    #[test]
    fn a_new_branch_and_a_fast_forward_are_pushed() {
        assert_eq!(decide(Some(B), None, &[], None).unwrap().step, Step::Push);
        assert_eq!(decide(Some(B), Some(A), &[], Some(true)).unwrap().step, Step::Push);
        assert_eq!(decide(Some(A), Some(A), &[], None).unwrap().step, Step::Current);
    }

    #[test]
    fn a_pinned_head_is_held_even_when_the_queued_head_is_a_fast_forward() {
        let pins = vec!["a Codex PASS in v.md".to_string()];
        for ancestor in [Some(true), Some(false), None] {
            let d = decide(Some(B), Some(A), &pins, ancestor).unwrap();
            assert_eq!(d.step, Step::Held, "{ancestor:?}");
            assert!(d.why.unwrap().contains("only the lander"));
        }
        // origin already at the queued head is nothing to do, pinned or not
        assert_eq!(decide(Some(A), Some(A), &pins, None).unwrap().step, Step::Current);
    }

    #[test]
    fn a_head_that_is_not_a_fast_forward_is_refused_and_an_unknown_is_an_error() {
        let d = decide(Some(B), Some(A), &[], Some(false)).unwrap();
        assert_eq!(d.step, Step::Refused);
        assert!(d.why.unwrap().contains("nothing is forced"));
        assert!(decide(Some(B), Some(A), &[], None).unwrap_err().contains("cannot tell"));
        assert_eq!(decide(None, Some(A), &[], None).unwrap().step, Step::Absent);
    }

    #[test]
    fn the_lock_is_taken_once_and_given_back() {
        let d = tempfile::tempdir().unwrap();
        let first = Lock::take(d.path()).unwrap();
        assert!(Lock::take(d.path()).is_err());
        drop(first);
        assert!(Lock::take(d.path()).is_ok());
    }
}
