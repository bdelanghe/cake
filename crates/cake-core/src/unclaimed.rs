//! Hunks no owner claims, as proposed draft slices: when the wip moves, each unclaimed hunk goes to
//! the slice its file's `intent` record names (`slice:<id>`, a slice the plan does not have yet).
//! One intent makes one slice. A hunk whose file names no new slice, or several, is left unclaimed
//! and said so: nothing is guessed. A proposal is plan text and nothing more. It writes no plan and
//! sends nothing; once in the plan it changes the plan's order hash, so it is served only inside an
//! order signed after it was added.

use serde::Serialize;

use crate::cut::Cut;
use crate::diff::Unit;
use crate::qual::Record;
use crate::resolve::{Problem, resolve};

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Proposal {
    /// the `[[slice]]` blocks to add to the plan's end, in order; empty = nothing to propose
    pub plan: String,
    pub slices: Vec<String>,
    /// each hunk that stays unclaimed, and why
    pub left: Vec<String>,
}

/// A string as TOML writes it (a JSON string is a TOML basic string).
fn quoted(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

/// The open intents on `path` that name a slice `cut` does not have: (slice id, record).
fn new_slices<'a>(cut: &Cut, path: &str, records: &'a [Record]) -> Vec<(&'a str, &'a Record)> {
    records
        .iter()
        .filter(|r| r.kind == "intent" && r.file == path)
        .flat_map(|r| {
            r.tags
                .iter()
                .filter_map(move |t| t.strip_prefix("slice:").map(|id| (id, r)))
        })
        .filter(|(id, _)| *id != "fridge" && !cut.slices.iter().any(|s| s.id == *id))
        .collect()
}

/// What the unclaimed hunks of `units` would become.
pub fn propose(cut: &Cut, units: &[Unit], records: &[Record]) -> Proposal {
    let mut out = Proposal::default();
    // slice id, its title, its hunks: in the order the hunks are met
    let mut made: Vec<(&str, &str, Vec<String>)> = vec![];
    for p in resolve(units, cut).err().unwrap_or_default() {
        let Problem::Unassigned { path, id, lines } = p else {
            continue;
        };
        let hunk = format!("{path}#{id}");
        // what a slice has to take: the whole unit, or only the lines of it nobody claims
        let claim = if lines.is_empty() {
            vec![hunk.clone()]
        } else {
            lines
        };
        let named = new_slices(cut, &path, records);
        let Some((slice, first)) = named.first().copied() else {
            out.left
                .push(format!("{hunk}: no intent record on its file names a new slice"));
            continue;
        };
        if named.iter().any(|(s, _)| *s != slice) {
            let mut ids: Vec<&str> = named.iter().map(|(s, _)| *s).collect();
            ids.sort();
            ids.dedup();
            out.left.push(format!(
                "{hunk}: the intent records on its file name several new slices: {}",
                ids.join(", ")
            ));
            continue;
        }
        match made.iter_mut().find(|(s, _, _)| *s == slice) {
            Some((_, title, hunks)) => {
                // one intent per slice: a second intent under the same slice id is not merged in
                if *title != first.summary {
                    out.left.push(format!(
                        "{hunk}: slice {slice} has another intent on another file; one slice has one intent"
                    ));
                    continue;
                }
                hunks.extend(claim);
            }
            None => made.push((slice, first.summary.as_str(), claim)),
        }
    }
    // the slice carries no title: its PR's is its intent record's, found by its `slice:` tag
    for (slice, _, hunks) in made {
        let take: Vec<String> = hunks.iter().map(|h| format!("  {},\n", quoted(h))).collect();
        out.plan += &format!(
            "\n[[slice]]\nid = {}\nbase = \"main\"\ntake = [\n{}]\n",
            quoted(slice),
            take.concat()
        );
        out.slices.push(slice.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(path: &str, id: &str) -> Unit {
        Unit {
            path: path.into(),
            id: id.into(),
            header: String::new(),
            body: "+x\n".into(),
            whole_file: false,
        }
    }

    fn intent(id: &str, file: &str, summary: &str, tags: &[&str]) -> String {
        serde_json::json!({"type": "annotation", "subject": file, "id": id,
            "created_at": format!("2026-12-02T00:00:0{id}Z"),
            "body": {"kind": "intent", "summary": summary, "tags": tags}})
        .to_string()
    }

    fn records(lines: &[String]) -> Vec<Record> {
        crate::qual::parse(&lines.join("\n"))
    }

    const PLAN: &str = "[fridge]\ntake=[]\n[[slice]]\nid='old'\ntitle='Old'\ntake=['a.rs#1']\n";

    #[test]
    fn unclaimed_hunks_become_one_draft_slice_per_intent_and_the_plan_then_resolves() {
        let cut = Cut::parse(PLAN).unwrap();
        let units = [unit("a.rs", "1"), unit("a.rs", "2"), unit("b.rs", "3"), unit("c.rs", "4")];
        let recs = records(&[
            intent("1", "a.rs", "Say \"hi\"", &["slice:hi"]),
            intent("2", "b.rs", "Say \"hi\"", &["slice:hi"]),
            intent("3", "c.rs", "Count", &["slice:count"]),
        ]);
        let p = propose(&cut, &units, &recs);
        assert_eq!(p.slices, ["hi", "count"]);
        assert!(p.left.is_empty(), "{:?}", p.left);
        let cut = Cut::parse(&format!("{PLAN}{}", p.plan)).unwrap();
        assert!(cut.slices[1..].iter().all(|s| s.draft.is_none()));
        assert!(cut.static_values().iter().all(|v| v.starts_with("old:")), "{}", p.plan);
        let owned = resolve(&units, &cut).unwrap();
        // the hunk the plan already had stays with its slice
        assert_eq!(owned["old"], [0]);
        assert_eq!(owned["hi"], [1, 2]);
        assert_eq!(owned["count"], [3]);
    }

    #[test]
    fn a_hunk_with_no_new_slice_or_several_is_left_unclaimed_and_says_why() {
        let cut = Cut::parse(PLAN).unwrap();
        let units = [unit("a.rs", "1"), unit("a.rs", "2"), unit("b.rs", "3"), unit("c.rs", "4")];
        let recs = records(&[
            // a slice the plan has, and an intent of no slice: neither is a new one
            intent("1", "a.rs", "Old", &["slice:old"]),
            intent("2", "a.rs", "Loose", &[]),
            intent("3", "b.rs", "One", &["slice:one"]),
            intent("4", "b.rs", "Two", &["slice:two"]),
            intent("5", "c.rs", "Fridge", &["slice:fridge"]),
        ]);
        let p = propose(&cut, &units, &recs);
        assert_eq!((p.plan.as_str(), p.slices.len()), ("", 0));
        assert_eq!(
            p.left,
            [
                "a.rs#2: no intent record on its file names a new slice",
                "b.rs#3: the intent records on its file name several new slices: one, two",
                "c.rs#4: no intent record on its file names a new slice",
            ]
        );
    }

    #[test]
    fn two_intents_under_one_slice_id_are_not_merged() {
        let cut = Cut::parse("[fridge]\ntake=[]\n").unwrap();
        let units = [unit("a.rs", "1"), unit("b.rs", "2")];
        let recs = records(&[
            intent("1", "a.rs", "One", &["slice:s"]),
            intent("2", "b.rs", "Two", &["slice:s"]),
        ]);
        let p = propose(&cut, &units, &recs);
        assert_eq!(p.slices, ["s"]);
        assert!(!p.plan.contains("b.rs"), "{}", p.plan);
        assert_eq!(
            p.left,
            ["b.rs#2: slice s has another intent on another file; one slice has one intent"]
        );
    }

    #[test]
    fn a_plan_that_claims_everything_proposes_nothing() {
        let cut = Cut::parse(PLAN).unwrap();
        assert_eq!(propose(&cut, &[unit("a.rs", "1")], &[]), Proposal::default());
    }
}
