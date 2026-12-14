//! The pipeline: one record per slice and its pull request, in the one schema cake and Changeling
//! share (Bobby 2026-12-12: "all prs are cake slices and all cake slices are prs (basically)").
//! A slice and its pull request are one item with one key, `owner/repo:<slice>`; a slice with no
//! pull request yet is the same item at an earlier stage.
//!
//! Each record is a full revision, never a delta: `key`, `id` (`owner/repo#n` once a pull request
//! exists, else null), `head` (the commit the record is about), `stage`, `next` (a "To <verb>"
//! title, or null), `why` (one line, or null), `owner` (`bobby`, `colleague:<login>` or
//! `process:<name>`, or null), `plan` and `slice`.
//!
//! cake places the stages it knows from the plan, the wip, the baked branches and the GitHub
//! snapshot: planned (To ice), iced (To bake), baked (To serve) and served. A served pull request's
//! later stages (checks, review, land) need its checks and reviews, which the snapshot does not
//! hold, so a served record says only what cake itself knows is next (a draft to mark ready, a head
//! that is not the baked commit); otherwise its `next` and `owner` are null and Changeling's own
//! rules place it.

use cake_gh::Pr;
use serde_json::{Value, json};

/// One slice of the plan as the pipeline sees it.
pub struct Slice {
    pub id: String,
    /// the branch its pull request is opened from
    pub head: String,
    /// the commit that branch holds in the wip's clone (local, else origin's), if it is baked
    pub baked: Option<String>,
}

/// What one plan's records are made from.
pub struct Inputs<'a> {
    /// `owner/name`
    pub repo: &'a str,
    /// the plan, as the records name it
    pub plan: &'a str,
    /// the wip commit the plan was read at
    pub wip: &'a str,
    /// `None` when the plan ices; else the first reason it does not
    pub not_iced: Option<&'a str>,
    pub slices: &'a [Slice],
    /// the open pull requests of the GitHub snapshot
    pub open: &'a [Pr],
}

const SERVE: &str = "process:cake-serve";
const STAND: &str = "process:cake-stand";

/// The records, in plan order.
pub fn records(i: &Inputs) -> Vec<Value> {
    let repo = i.repo.to_ascii_lowercase();
    i.slices
        .iter()
        .map(|s| {
            let pr = i.open.iter().find(|p| p.head == s.head && p.state == "open");
            let (id, head, stage, next, why, owner) = match (pr, i.not_iced) {
                (Some(p), _) => {
                    let id = Some(format!("{repo}#{}", p.number));
                    let head = p.head_sha.clone();
                    match &s.baked {
                        Some(b) if *b != p.head_sha => (
                            id,
                            head,
                            "served",
                            Some("To serve"),
                            Some("the pull request's head is not the slice's baked commit".to_string()),
                            Some(SERVE),
                        ),
                        _ if p.draft => (
                            id,
                            head,
                            "served",
                            Some("To mark ready"),
                            Some("opened as a draft; pull requests are always ready".to_string()),
                            Some(SERVE),
                        ),
                        _ => (id, head, "served", None, None, None),
                    }
                }
                (None, Some(r)) => (
                    None,
                    i.wip.to_string(),
                    "planned",
                    Some("To ice"),
                    Some(r.to_string()),
                    Some(STAND),
                ),
                (None, None) => match &s.baked {
                    Some(b) => (None, b.clone(), "baked", Some("To serve"), None, Some(SERVE)),
                    None => (None, i.wip.to_string(), "iced", Some("To bake"), None, Some(SERVE)),
                },
            };
            json!({
                "key": format!("{repo}:{}", s.id),
                "id": id,
                "head": head,
                "stage": stage,
                "next": next,
                "why": why,
                "owner": owner,
                "plan": i.plan,
                "slice": s.id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(n: u64, head: &str, sha: &str, draft: bool) -> Pr {
        Pr {
            number: n,
            head: head.into(),
            base: "main".into(),
            title: String::new(),
            body: String::new(),
            draft,
            state: "open".into(),
            node_id: String::new(),
            assignees: vec![],
            reviewers: vec![],
            labels: vec![],
            head_sha: sha.into(),
        }
    }

    fn slice(id: &str, baked: Option<&str>) -> Slice {
        Slice { id: id.into(), head: format!("stack/{id}"), baked: baked.map(str::to_string) }
    }

    fn by_slice(v: &[Value], id: &str) -> Value {
        v.iter().find(|r| r["slice"] == id).cloned().unwrap()
    }

    #[test]
    fn each_slice_is_placed_at_the_stage_cake_knows() {
        let slices = [
            slice("a", None),
            slice("b", Some("bbb")),
            slice("c", Some("ccc")),
            slice("d", Some("ddd")),
            slice("e", Some("eee")),
        ];
        let open = [pr(3, "stack/c", "ccc", false), pr(4, "stack/d", "old", false), pr(5, "stack/e", "eee", true)];
        let i = Inputs { repo: "O/R", plan: "cake/live/pr.toml", wip: "www", not_iced: None, slices: &slices, open: &open };
        let v = records(&i);
        assert_eq!(v.len(), 5);
        let a = by_slice(&v, "a");
        assert_eq!((a["stage"].as_str(), a["next"].as_str(), a["head"].as_str()), (Some("iced"), Some("To bake"), Some("www")));
        assert_eq!(a["key"], "o/r:a");
        assert!(a["id"].is_null());
        let b = by_slice(&v, "b");
        assert_eq!((b["stage"].as_str(), b["next"].as_str(), b["head"].as_str()), (Some("baked"), Some("To serve"), Some("bbb")));
        let c = by_slice(&v, "c");
        assert_eq!((c["stage"].as_str(), c["id"].as_str(), c["head"].as_str()), (Some("served"), Some("o/r#3"), Some("ccc")));
        // nothing cake knows is next: Changeling's rules place it
        assert!(c["next"].is_null() && c["owner"].is_null() && c["why"].is_null());
        let d = by_slice(&v, "d");
        assert_eq!((d["next"].as_str(), d["head"].as_str()), (Some("To serve"), Some("old")));
        let e = by_slice(&v, "e");
        assert_eq!((e["next"].as_str(), e["owner"].as_str()), (Some("To mark ready"), Some("process:cake-serve")));
        for r in &v {
            let mut keys: Vec<&String> = r.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, ["head", "id", "key", "next", "owner", "plan", "slice", "stage", "why"]);
        }
    }

    #[test]
    fn a_plan_that_does_not_ice_is_planned_until_served() {
        let slices = [slice("a", Some("aaa")), slice("b", None)];
        let open = [pr(9, "stack/b", "bbb", false)];
        let i = Inputs { repo: "o/r", plan: "p", wip: "www", not_iced: Some("2 hunks no slice claims"), slices: &slices, open: &open };
        let v = records(&i);
        let a = by_slice(&v, "a");
        assert_eq!((a["stage"].as_str(), a["next"].as_str(), a["why"].as_str()), (Some("planned"), Some("To ice"), Some("2 hunks no slice claims")));
        assert_eq!(a["owner"], "process:cake-stand");
        // a pull request already open stays served: icing the plan again does not unserve it
        assert_eq!(by_slice(&v, "b")["stage"], "served");
    }
}
