//! What the fridge holds, entry by entry: each `[fridge] take` selector with the qualifier record
//! that says why it is held and what happens to it next. The record is of kind `fridge`, on any
//! file, tagged `take:<selector>` (the selector exactly as the plan writes it) and with one state:
//! `state:draft-next`, `state:keep`, or `state:decide` with `who:<name>`. Nothing is typed in the
//! plan: no record, no reason.

use serde::Serialize;

use crate::cut::Cut;
use crate::qual::Record;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    DraftNext,
    Decide,
    Keep,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub take: String,
    pub state: Option<State>,
    /// who decides, for `decide`
    pub who: Option<String>,
    pub why: Option<String>,
    /// when its oldest open record was made: how long it has been held for a stated reason
    pub since: Option<String>,
    /// whole days from `since` to now; `None` when there is no record or no date to count from
    pub age_days: Option<u64>,
    /// what its record lacks; empty = it has a reason and one state
    pub problems: Vec<String>,
}

impl Entry {
    /// The entry in one line.
    pub fn line(&self) -> String {
        if !self.problems.is_empty() {
            return format!("{}: {}", self.take, self.problems.join("; "));
        }
        let state = match self.state {
            Some(State::DraftNext) => "draft next".to_string(),
            Some(State::Decide) => {
                format!("needs a decision from {}", self.who.as_deref().unwrap_or(""))
            }
            Some(State::Keep) => "keep".to_string(),
            None => String::new(),
        };
        let age = match self.age_days {
            Some(1) => ", held 1 day".to_string(),
            Some(n) => format!(", held {n} days"),
            None => String::new(),
        };
        format!("{}: {state}{age}: {}", self.take, self.why.as_deref().unwrap_or(""))
    }
}

/// The values of `r`'s tags that start with `prefix`.
fn tagged<'a>(r: &'a Record, prefix: &str) -> Vec<&'a str> {
    r.tags
        .iter()
        .filter_map(|t| t.strip_prefix(prefix))
        .collect()
}

/// Every entry of `cut`'s fridge at `now` (unix seconds), oldest first, then those of no known age, each
/// in plan order. Of several open records for one entry the newest gives its reason and state, and
/// the oldest its age (`records` is oldest first, as `qual::parse` gives it).
pub fn entries(cut: &Cut, records: &[Record], now: u64) -> Vec<Entry> {
    let mut all: Vec<Entry> = cut
        .fridge
        .take
        .iter()
        .map(|take| {
            let mut e = Entry {
                take: take.clone(),
                state: None,
                who: None,
                why: None,
                since: None,
                age_days: None,
                problems: vec![],
            };
            let mine: Vec<&Record> = records
                .iter()
                .filter(|r| r.kind == "fridge" && tagged(r, "take:").contains(&take.as_str()))
                .collect();
            let (Some(first), Some(r)) = (mine.first(), mine.last()) else {
                e.problems.push("no record says why it is held".into());
                return e;
            };
            e.since = Some(first.created_at.clone());
            e.age_days = first
                .created_at
                .get(..10)
                .and_then(|d| crate::shelf::parse_date(d).ok())
                .map(|t| now.saturating_sub(t) / 86_400);
            if r.summary.is_empty() {
                e.problems.push("its record gives no reason".into());
            } else {
                e.why = Some(r.summary.clone());
            }
            match tagged(r, "state:").as_slice() {
                ["draft-next"] => e.state = Some(State::DraftNext),
                ["keep"] => e.state = Some(State::Keep),
                ["decide"] => {
                    e.state = Some(State::Decide);
                    match tagged(r, "who:").as_slice() {
                        [who] if !who.is_empty() => e.who = Some(who.to_string()),
                        _ => e.problems.push("it needs a decision and names no one person".into()),
                    }
                }
                [] => e.problems.push("its record gives no state".into()),
                other => e.problems.push(format!(
                    "its record's state is not one of draft-next, decide, keep: {}",
                    other.join(", ")
                )),
            }
            e
        })
        .collect();
    all.sort_by_key(|e| std::cmp::Reverse(e.age_days));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(takes: &[&str]) -> Cut {
        let list: Vec<String> = takes.iter().map(|t| format!("'{t}'")).collect();
        Cut::parse(&format!("[fridge]\ntake=[{}]\n", list.join(","))).unwrap()
    }

    fn now() -> u64 {
        crate::shelf::parse_date("2026-12-03").unwrap()
    }

    fn record(at: &str, summary: &str, tags: &[&str]) -> String {
        // an id of its own: records of one day are not one record
        let id = format!("{at} {}", tags.join(" "));
        serde_json::json!({"type": "annotation", "subject": "a.txt", "id": id, "created_at": at,
            "body": {"kind": "fridge", "summary": summary, "tags": tags}})
        .to_string()
    }

    #[test]
    fn each_entry_has_its_records_reason_and_one_state() {
        let text = [
            record("2026-12-01", "The tests come next", &["take:a.txt", "state:draft-next"]),
            record("2026-12-01", "Local machine setup", &["take:nix/**", "state:keep"]),
            record("2026-12-02", "It deletes data", &["take:b.txt", "state:decide", "who:owner"]),
        ]
        .join("\n");
        // the plan names the newest first; the list is oldest first
        let es = entries(&cut(&["b.txt", "a.txt", "nix/**"]), &crate::qual::parse(&text), now());
        assert!(es.iter().all(|e| e.problems.is_empty()), "{es:?}");
        assert_eq!(es[0].line(), "a.txt: draft next, held 2 days: The tests come next");
        assert_eq!(es[1].line(), "nix/**: keep, held 2 days: Local machine setup");
        assert_eq!(
            es[2].line(),
            "b.txt: needs a decision from owner, held 1 day: It deletes data"
        );
        assert_eq!(es[2].since.as_deref(), Some("2026-12-02"));
    }

    #[test]
    fn an_entry_with_no_record_or_half_of_one_says_what_is_missing() {
        let text = [
            record("2026-12-01", "Why", &["take:b"]),
            record("2026-12-02", "Why", &["take:c", "state:decide"]),
            record("2026-12-03", "Why", &["take:d", "state:keep", "state:draft-next"]),
            record("2026-12-04", "", &["take:e", "state:keep"]),
        ]
        .join("\n");
        let es = entries(&cut(&["a", "b", "c", "d", "e"]), &crate::qual::parse(&text), now());
        let lines: Vec<String> = es.iter().map(Entry::line).collect();
        // "a" has no age, so it is last
        assert_eq!(
            lines,
            [
                "b: its record gives no state",
                "c: it needs a decision and names no one person",
                "d: its record's state is not one of draft-next, decide, keep: keep, draft-next",
                "e: its record gives no reason",
                "a: no record says why it is held",
            ]
        );
    }

    #[test]
    fn the_newest_record_counts_and_another_selectors_does_not() {
        let text = [
            record("2026-12-01", "Old", &["take:a", "state:keep"]),
            record("2026-12-02", "New", &["take:a", "state:draft-next"]),
            record("2026-12-03", "Other", &["take:ab", "state:keep"]),
        ]
        .join("\n");
        let es = entries(&cut(&["a"]), &crate::qual::parse(&text), now());
        // the newest record's reason, the oldest record's age
        assert_eq!(es[0].line(), "a: draft next, held 2 days: New");
        assert_eq!(es[0].since.as_deref(), Some("2026-12-01"));
    }
}
