//! Which state a slice's open PR is in, derived from its draft flag, its checks and its qualifier
//! records; never typed.
//!
//! - red draft: a draft whose failing checks are all expected. Each has an open record of kind
//!   `fail` tagged `slice:<id>`, `check:<the check's name>` and `test:<the failing test>`, and the
//!   slice has an `intent` record with the same slice tag.
//! - green draft: a draft whose CI finished green.
//! - ready: not a draft, and its CI finished green.
//!
//! A draft may fail CI; ready and merge need finished green. Anything else is a problem and says
//! why. Nothing here skips or weakens a check: an expected failure is still a failure.

use cake_core::qual::Record;
use serde::Serialize;

use crate::read::{CheckStatus, SliceStatus};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
pub enum Phase {
    NoPr,
    /// its checks have not finished, or none ran
    Waiting { draft: bool, why: String },
    /// the tests its records say fail, `check: test`
    RedDraft { tests: Vec<String> },
    GreenDraft,
    Ready,
    Problem { why: Vec<String> },
}

impl Phase {
    pub fn line(&self) -> String {
        match self {
            Phase::NoPr => "no open PR".into(),
            Phase::Waiting { draft, why } => {
                format!("{}: {why}", if *draft { "draft" } else { "ready, not proved" })
            }
            Phase::RedDraft { tests } => format!("red draft, expected: {}", tests.join("; ")),
            Phase::GreenDraft => "green draft".into(),
            Phase::Ready => "ready".into(),
            Phase::Problem { why } => format!("problem: {}", why.join("; ")),
        }
    }
}

/// Why `checks` are not finished green, or `None` when they are. Every check must have completed;
/// a required one must have succeeded (a skipped one proved nothing), and at least one succeeded.
/// `Err` = the names of the checks that failed.
fn unfinished(checks: &[CheckStatus]) -> Result<Option<String>, Vec<String>> {
    let failed: Vec<String> = checks
        .iter()
        .filter(|c| {
            c.status == "completed"
                && !matches!(c.conclusion.as_str(), "success" | "neutral" | "skipped")
        })
        .map(|c| c.name.clone())
        .collect();
    if !failed.is_empty() {
        return Err(failed);
    }
    let waiting: Vec<&str> = checks
        .iter()
        .filter(|c| c.status != "completed" || (c.required && c.conclusion != "success"))
        .map(|c| c.name.as_str())
        .collect();
    Ok(if !waiting.is_empty() {
        Some(format!("not finished green: {}", waiting.join(", ")))
    } else if !checks.iter().any(|c| c.conclusion == "success") {
        Some("no check succeeded".into())
    } else {
        None
    })
}

fn tag<'a>(r: &'a Record, prefix: &str) -> Option<&'a str> {
    r.tags
        .iter()
        .find_map(|t| t.strip_prefix(prefix))
        .filter(|v| !v.is_empty())
}

/// The state of `s`, with the wip's open `records`.
pub fn phase(s: &SliceStatus, records: &[Record]) -> Phase {
    if s.pr.is_none() {
        return Phase::NoPr;
    }
    let failed = match unfinished(&s.checks) {
        Ok(Some(why)) => return Phase::Waiting { draft: s.draft, why },
        Ok(None) if s.draft => return Phase::GreenDraft,
        Ok(None) => return Phase::Ready,
        Err(failed) => failed,
    };
    if !s.draft {
        return Phase::Problem {
            why: vec![format!("ready with failing CI: {}", failed.join(", "))],
        };
    }
    let own = format!("slice:{}", s.slice);
    let mine: Vec<&Record> = records.iter().filter(|r| r.tags.contains(&own)).collect();
    let mut tests = vec![];
    let mut why = vec![];
    if !mine.iter().any(|r| r.kind == "intent") {
        why.push("no intent record".to_string());
    }
    for check in &failed {
        let expected: Vec<&str> = mine
            .iter()
            .filter(|r| r.kind == "fail" && tag(r, "check:") == Some(check.as_str()))
            .filter_map(|r| tag(r, "test:"))
            .collect();
        if expected.is_empty() {
            why.push(format!("{check} fails and no record names the test expected to fail"));
        }
        tests.extend(expected.iter().map(|t| format!("{check}: {t}")));
    }
    if why.is_empty() {
        Phase::RedDraft { tests }
    } else {
        Phase::Problem { why }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, status: &str, conclusion: &str, required: bool) -> CheckStatus {
        CheckStatus {
            name: name.into(),
            status: status.into(),
            conclusion: conclusion.into(),
            required,
        }
    }

    fn slice(draft: bool, checks: Vec<CheckStatus>) -> SliceStatus {
        SliceStatus {
            slice: "s".into(),
            branch: "stack/1-s".into(),
            pr: Some(1),
            state: "open".into(),
            draft,
            mergeable: None,
            merge_state: String::new(),
            checks,
            review_decision: "NONE".into(),
        }
    }

    fn record(id: &str, kind: &str, tags: &[&str]) -> Record {
        let line = serde_json::json!({"type": "annotation", "subject": "a.rs", "id": id,
            "body": {"kind": kind, "summary": "x", "tags": tags}})
        .to_string();
        cake_core::qual::parse(&line).remove(0)
    }

    fn red() -> Vec<CheckStatus> {
        vec![
            check("unit", "completed", "failure", false),
            check("lint", "completed", "success", false),
        ]
    }

    #[test]
    fn a_draft_is_red_only_when_every_failing_check_names_its_test() {
        let recs = [
            record("1", "intent", &["slice:s"]),
            record("2", "fail", &["slice:s", "check:unit", "test:it_counts"]),
        ];
        assert_eq!(
            phase(&slice(true, red()), &recs).line(),
            "red draft, expected: unit: it_counts"
        );
        // no intent; no record; a record with no test; another slice's record
        for recs in [
            &recs[1..],
            &recs[..1],
            &[recs[0].clone(), record("3", "fail", &["slice:s", "check:unit"])],
            &[recs[0].clone(), record("4", "fail", &["slice:t", "check:unit", "test:x"])],
        ] {
            assert!(
                matches!(phase(&slice(true, red()), recs), Phase::Problem { .. }),
                "{recs:?}"
            );
        }
        // one expected failure does not cover another
        let mut two = red();
        two.push(check("nix", "completed", "failure", false));
        assert_eq!(
            phase(&slice(true, two), &recs).line(),
            "problem: nix fails and no record names the test expected to fail"
        );
    }

    #[test]
    fn ready_needs_finished_green_and_no_record_excuses_a_failure() {
        let recs = [
            record("1", "intent", &["slice:s"]),
            record("2", "fail", &["slice:s", "check:unit", "test:it_counts"]),
        ];
        assert_eq!(
            phase(&slice(false, red()), &recs).line(),
            "problem: ready with failing CI: unit"
        );
        let green = vec![check("unit", "completed", "success", true)];
        assert_eq!(phase(&slice(false, green.clone()), &[]), Phase::Ready);
        assert_eq!(phase(&slice(true, green), &[]), Phase::GreenDraft);
    }

    #[test]
    fn running_missing_skipped_or_no_checks_are_not_green() {
        for (checks, why) in [
            (vec![check("unit", "in_progress", "", false)], "not finished green: unit"),
            (vec![check("unit", "missing", "", true)], "not finished green: unit"),
            (
                vec![
                    check("lint", "completed", "success", false),
                    check("unit", "completed", "skipped", true),
                ],
                "not finished green: unit",
            ),
            (vec![check("unit", "completed", "skipped", false)], "no check succeeded"),
            (vec![], "no check succeeded"),
        ] {
            for draft in [true, false] {
                assert_eq!(
                    phase(&slice(draft, checks.clone()), &[]),
                    Phase::Waiting { draft, why: why.into() }
                );
            }
        }
    }
}
