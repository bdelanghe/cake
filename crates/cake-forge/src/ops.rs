//! What serving the cake onto a forge takes, as neutral operations. Planning and diffing are here,
//! once, for every forge; a forge only translates the operations to its wire (`Forge::translate`).

use anyhow::Result;
use serde_json::{Value, json};

use crate::want::{Want, Wants, app_footer};
use crate::{ChangeRequest, Difference, Stack};

/// What a forge can keep, so the planner asks for nothing it cannot do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capabilities {
    /// the forge keeps a chain of change requests together as one native stack
    pub stacks: bool,
}

/// A change request: one already open, or the one this plan creates for a slice (its number does
/// not exist until the plan runs).
#[derive(Debug, Clone, PartialEq)]
pub enum Ref {
    Number(u64),
    Slice(String),
}

/// One thing a forge is asked to do, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// open a change request for the slice
    Open(Want),
    /// change an open one's base, title or body (only the fields given); `draft` is the draft state
    /// it should have afterwards (a forge that keeps draft state in the title needs it to keep it)
    Edit {
        slice: String,
        number: u64,
        draft: bool,
        base: Option<String>,
        title: Option<String>,
        body: Option<String>,
    },
    /// make it a draft, or ready for review
    Draft {
        slice: String,
        target: Ref,
        handle: String,
        draft: bool,
    },
    Assignees {
        slice: String,
        target: Ref,
        add: Vec<String>,
        remove: Vec<String>,
    },
    Reviewers {
        slice: String,
        target: Ref,
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// the labels it has afterwards (empty: none)
    Labels {
        slice: String,
        target: Ref,
        set: Vec<String>,
    },
    /// keep these together as a new native stack, bottom to top
    Stack(Vec<Ref>),
    /// put these on top of an existing native stack
    StackAdd { stack: u64, items: Vec<Ref> },
    /// dissolve a native stack (its change requests stay open)
    Unstack { stack: u64 },
}

fn sorted(v: &[String]) -> Vec<String> {
    let mut v = v.to_vec();
    v.sort();
    v.dedup();
    v
}

/// The operations that make `have` (the open change request, or `None` for one about to be opened)
/// hold `w`'s draft state, assignees, reviewers and labels; each difference goes to `diffs`.
fn state_ops(w: &Want, have: Option<&ChangeRequest>, diffs: &mut Vec<Difference>) -> Vec<Op> {
    let target = match have {
        Some(p) => Ref::Number(p.number),
        None => Ref::Slice(w.slice.clone()),
    };
    let empty = ChangeRequest {
        number: 0,
        head: w.head.clone(),
        base: w.base.clone(),
        title: w.title.clone(),
        body: w.body.clone(),
        draft: w.draft,
        state: "open".into(),
        handle: String::new(),
        assignees: vec![],
        reviewers: vec![],
        labels: vec![],
        head_sha: String::new(),
    };
    let p = have.unwrap_or(&empty);
    let mut ops = vec![];
    let mut differ = |field: &str, forge: Value, cake: Value| {
        if have.is_some() {
            diffs.push(Difference {
                slice: Some(w.slice.clone()),
                change: Some(p.number),
                field: field.into(),
                forge,
                cake,
            });
        }
    };
    let slice = || w.slice.clone();
    if p.draft != w.draft {
        differ("draft", json!(p.draft), json!(w.draft));
        ops.push(Op::Draft {
            slice: slice(),
            target: target.clone(),
            handle: p.handle.clone(),
            draft: w.draft,
        });
    }
    if let Some(want) = &w.assignees {
        let (want, got) = (sorted(want), sorted(&p.assignees));
        if want != got {
            differ("assignees", json!(got), json!(want));
            ops.push(Op::Assignees {
                slice: slice(),
                target: target.clone(),
                add: want.iter().filter(|a| !got.contains(a)).cloned().collect(),
                remove: got.iter().filter(|a| !want.contains(a)).cloned().collect(),
            });
        }
    }
    if let Some(want) = &w.reviewers {
        let (want, got) = (sorted(want), sorted(&p.reviewers));
        if want != got {
            differ("reviewers", json!(got), json!(want));
            ops.push(Op::Reviewers {
                slice: slice(),
                target: target.clone(),
                add: want.iter().filter(|a| !got.contains(a)).cloned().collect(),
                remove: got.iter().filter(|a| !want.contains(a)).cloned().collect(),
            });
        }
    }
    if let Some(want) = &w.labels {
        let (want, got) = (sorted(want), sorted(&p.labels));
        if want != got {
            differ("labels", json!(got), json!(want));
            ops.push(Op::Labels {
                slice: slice(),
                target,
                set: want,
            });
        }
    }
    ops
}

/// The operations that serve the cake's slices as new change requests: one per slice in order (with
/// its assignees, reviewers and labels), then, where the forge has native stacks, one stack per
/// chain of two or more.
pub fn plan_create(ws: &Wants, caps: Capabilities) -> Vec<Op> {
    let mut ops = Vec::new();
    for w in &ws.list {
        ops.push(Op::Open(w.clone()));
        ops.extend(state_ops(w, None, &mut vec![]));
    }
    if caps.stacks {
        for chain in ws.chains.iter().filter(|c| c.len() >= 2) {
            ops.push(Op::Stack(
                chain
                    .iter()
                    .map(|&i| Ref::Slice(ws.list[i].slice.clone()))
                    .collect(),
            ));
        }
    }
    ops
}

/// Serve the cake onto what is already open: a slice whose head has an open change request keeps it
/// (only the fields that differ: base, title, body); a slice without one gets a new one. Where the
/// forge has native stacks, each chain of two or more is kept when an existing stack already is the
/// chain, extended when it is the chain's bottom, else dissolved and made again.
pub fn plan_update(
    wants: &Wants,
    open: &[ChangeRequest],
    stacks: &[Stack],
    caps: Capabilities,
) -> Result<(Vec<Op>, Vec<Difference>)> {
    let (ws, chains) = (&wants.list, &wants.chains);
    let mut ops = Vec::new();
    let mut diffs = Vec::new();
    // slice -> its change request's number, when one is open
    let mut number: Vec<Option<u64>> = Vec::new();
    for w in ws {
        let Some(p) = open.iter().find(|p| p.head == w.head && p.state == "open") else {
            diffs.push(Difference {
                slice: Some(w.slice.clone()),
                change: None,
                field: "change".into(),
                forge: Value::Null,
                cake: json!(format!("{} into {}", w.head, w.base)),
            });
            ops.push(Op::Open(w.clone()));
            ops.extend(state_ops(w, None, &mut diffs));
            number.push(None);
            continue;
        };
        let (mut base, mut title, mut body) = (None, None, None);
        // a footer an app appended to the body is the forge's, not the cake's: compared without it,
        // and kept when the body is edited
        let (theirs_body, footer) = app_footer(&p.body);
        for (field, theirs, cake) in [
            ("base", p.base.as_str(), w.base.as_str()),
            ("title", &p.title, &w.title),
            ("body", theirs_body, &w.body),
        ] {
            if theirs.trim_end() != cake.trim_end() {
                let sent = if field == "body" && !footer.is_empty() {
                    format!("{}\n\n{footer}", cake.trim_end())
                } else {
                    cake.to_string()
                };
                match field {
                    "base" => base = Some(sent),
                    "title" => title = Some(sent),
                    _ => body = Some(sent),
                }
                diffs.push(Difference {
                    slice: Some(w.slice.clone()),
                    change: Some(p.number),
                    field: field.into(),
                    forge: json!(theirs),
                    cake: json!(cake),
                });
            }
        }
        if base.is_some() || title.is_some() || body.is_some() {
            ops.push(Op::Edit {
                slice: w.slice.clone(),
                number: p.number,
                draft: w.draft,
                base,
                title,
                body,
            });
        }
        ops.extend(state_ops(w, Some(p), &mut diffs));
        number.push(Some(p.number));
    }
    // an open change request stacked on a slice's branch that no slice serves (a slice dropped from
    // the cake): named, never closed
    for p in open.iter().filter(|p| p.state == "open") {
        if !ws.iter().any(|w| w.head == p.head) && ws.iter().any(|w| w.head == p.base) {
            diffs.push(Difference {
                slice: None,
                change: Some(p.number),
                field: "unserved".into(),
                forge: json!(format!("{} on {}", p.head, p.base)),
                cake: Value::Null,
            });
        }
    }
    if !caps.stacks {
        return Ok((ops, diffs));
    }
    let item = |i: usize| match number[i] {
        Some(n) => Ref::Number(n),
        None => Ref::Slice(ws[i].slice.clone()),
    };
    let show = |r: &Ref| match r {
        Ref::Number(n) => json!(n),
        Ref::Slice(s) => json!({ "$pr": s }),
    };
    for chain in chains.iter().filter(|c| c.len() >= 2) {
        let want: Vec<Ref> = chain.iter().map(|&i| item(i)).collect();
        let known: Vec<u64> = chain.iter().filter_map(|&i| number[i]).collect();
        let held = stacks
            .iter()
            .find(|s| s.changes.iter().any(|n| known.contains(n)));
        let want_json: Vec<Value> = want.iter().map(show).collect();
        let Some(s) = held else {
            diffs.push(Difference {
                slice: None,
                change: None,
                field: "stack".into(),
                forge: Value::Null,
                cake: json!(want_json),
            });
            ops.push(Op::Stack(want));
            continue;
        };
        let have: Vec<Ref> = s.changes.iter().map(|n| Ref::Number(*n)).collect();
        if have == want {
            continue;
        }
        diffs.push(Difference {
            slice: None,
            change: Some(s.number),
            field: "stack".into(),
            forge: json!(s.changes),
            cake: json!(want_json),
        });
        if want.starts_with(&have) {
            ops.push(Op::StackAdd {
                stack: s.number,
                items: want[have.len()..].to_vec(),
            });
        } else {
            ops.push(Op::Unstack { stack: s.number });
            ops.push(Op::Stack(want));
        }
    }
    Ok((ops, diffs))
}
