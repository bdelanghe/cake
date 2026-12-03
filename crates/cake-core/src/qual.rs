//! A slice's PR fields, rendered from its qualifier records and its selectors, and nothing else
//! (Bobby, 2026-12-02: "derived from qualifier and selectors"; "structured helpful provable and
//! cache bustable").
//!
//! Qualifier records are the `.qual` files (JSONL, one record a line) that `qualifier record` writes
//! next to the code. They ride on the wip and are never served as files (they are in the fridge's
//! `never`), so they are read from the wip's tree. A slice's records are the open annotations whose
//! subject is a file the slice changes. Among them:
//! - `intent`: why the slice exists. Its summary is the PR title, its detail the body's why. A
//!   slice with no intent record is not rendered: it is held, and serve names it.
//!   An intent tagged `slice:<id>` is that slice's only; an untagged one is every slice's that
//!   changes its file. Several intents: the earliest is the title, all are the why.
//! - every other kind (`pass`, `fail`, `concern`, `blocker`, …): a claim, listed with its record id
//!   and `ref`, so each one can be checked against the record that makes it.
//!
//! Records superseded by a later one (`supersedes`) are gone; a `resolve` closes the one it
//! supersedes and is not itself a claim.
//!
//! The body carries `cake-pr/<version> inputs sha256:<hash>`: the hash of every input the
//! rendering read, so a changed record or selector renders anew and a stale body shows.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::derive::{Facts, Place};
use crate::tree::git;

/// Bump when the rendering changes, so every body renders anew.
pub const RENDERER: &str = "cake-pr/1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Record {
    pub id: String,
    /// the file the record is about, its span (`:42`, `:42:58`) taken off
    pub file: String,
    /// the subject as written, span kept
    pub subject: String,
    pub kind: String,
    pub summary: String,
    pub detail: String,
    /// where it was observed (`git:<sha>`), as written
    pub r#ref: String,
    pub issuer: String,
    pub created_at: String,
    pub tags: Vec<String>,
}

/// `path:42` or `path:42:58` -> `path`.
fn file_of(subject: &str) -> String {
    let mut s = subject;
    for _ in 0..2 {
        if let Some((head, tail)) = s.rsplit_once(':')
            && !tail.is_empty()
            && tail.chars().all(|c| c.is_ascii_digit())
        {
            s = head;
        }
    }
    s.to_string()
}

fn str_of(v: &serde_json::Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// The open annotations in `.qual` text (every file's lines together), oldest first. A line that
/// is not a JSON annotation is skipped.
pub fn parse(text: &str) -> Vec<Record> {
    let mut all: Vec<(Record, String)> = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if str_of(&v, "type") != "annotation" {
            continue;
        }
        let body = v.get("body").cloned().unwrap_or_default();
        let subject = str_of(&v, "subject");
        let r = Record {
            id: str_of(&v, "id"),
            file: file_of(&subject),
            subject,
            kind: str_of(&body, "kind"),
            summary: str_of(&body, "summary").trim().to_string(),
            detail: str_of(&body, "detail").trim().to_string(),
            r#ref: str_of(&body, "ref"),
            issuer: str_of(&v, "issuer"),
            created_at: str_of(&v, "created_at"),
            tags: body
                .get("tags")
                .and_then(|t| t.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        };
        if r.id.is_empty() || r.kind.is_empty() {
            continue;
        }
        all.push((r, str_of(&body, "supersedes")));
    }
    let gone: Vec<String> = all
        .iter()
        .filter(|(_, s)| !s.is_empty())
        .map(|(_, s)| s.clone())
        .collect();
    let mut out: Vec<Record> = all
        .into_iter()
        .map(|(r, _)| r)
        .filter(|r| r.kind != "resolve" && !gone.contains(&r.id))
        .collect();
    out.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
    out.dedup_by(|a, b| a.id == b.id);
    out
}

/// Every `.qual` file's records in `tree` (a commit or tree id of `repo`).
pub fn read(repo: &Path, tree: &str) -> Result<Vec<Record>> {
    let names = git(repo, &["ls-tree", "-r", "--name-only", tree], &[], None)?;
    let mut text = String::new();
    for name in names
        .lines()
        .filter(|n| *n == ".qual" || n.ends_with("/.qual"))
    {
        text += &git(
            repo,
            &["cat-file", "-p", &format!("{tree}:{name}")],
            &[],
            None,
        )?;
        text += "\n";
    }
    Ok(parse(&text))
}

fn ref_line(refs: &serde_json::Value) -> String {
    refs.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let url = str_of(r, "url");
            if url.is_empty() || url.starts_with("file://") {
                return None;
            }
            let label = str_of(r, "label");
            Some(if label.is_empty() {
                url
            } else {
                format!("[{label}]({url})")
            })
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Intents from the cycles (Bobby, 2026-12-02: "the intent should come from the cycles"): a
/// slice-to-cycle map (`{"slices": [{"repo", "slice", "node", "week", "owner", "intent": {"title",
/// "goalTitle", "step"}, "refs": [{"url", "label"}]}]}`) gives each mapped slice of `repo` (every
/// repo's when `repo` is empty) one intent record: the cycle node's title (`nodeTitle`, else its
/// short `title`) is the PR title, its goal
/// step the why, its week, owner and refs the context. The record is about the slice, not a file
/// (`file` is empty, tagged `slice:<id>`). A slice the map leaves out gets none, so it is held.
pub fn from_cycle_map(text: &str, repo: &str) -> Result<Vec<Record>> {
    let v: serde_json::Value = serde_json::from_str(text)?;
    let generated = str_of(&v, "generated");
    let mut out = vec![];
    for s in v
        .get("slices")
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
    {
        if !repo.is_empty() && str_of(s, "repo") != repo {
            continue;
        }
        let (slice, node) = (str_of(s, "slice"), str_of(s, "node"));
        let intent = s.get("intent").cloned().unwrap_or_default();
        // the node's full title (up to 40 characters) over its short label (up to 22)
        let mut title = str_of(&intent, "nodeTitle");
        if title.is_empty() {
            title = str_of(&intent, "title");
        }
        if slice.is_empty() || node.is_empty() || title.is_empty() {
            continue;
        }
        let mut detail = str_of(&intent, "step");
        let context: Vec<String> = [
            ("cycle goal", str_of(&intent, "goalTitle")),
            ("week", str_of(s, "week")),
            ("owner", str_of(s, "owner")),
        ]
        .into_iter()
        .filter(|(_, x)| !x.is_empty())
        .map(|(k, x)| format!("{k}: {x}"))
        .collect();
        if !context.is_empty() {
            if !detail.is_empty() {
                detail += "\n\n";
            }
            detail += &context.join(" · ");
        }
        out.push(Record {
            id: format!("{node}#{slice}"),
            file: String::new(),
            subject: node,
            kind: "intent".into(),
            summary: title.trim().to_string(),
            detail: detail.trim().to_string(),
            r#ref: ref_line(s.get("refs").unwrap_or(&serde_json::Value::Null)),
            issuer: "cycle-skill-tree".into(),
            created_at: generated.clone(),
            tags: vec![format!("slice:{slice}")],
        });
    }
    Ok(out)
}

/// The records about the files `slice` changes (and the intents about the slice itself): its
/// intents, then its claims.
pub fn for_slice<'a>(
    slice: &str,
    files: &[String],
    records: &'a [Record],
) -> (Vec<&'a Record>, Vec<&'a Record>) {
    let tag = format!("slice:{slice}");
    let mine: Vec<&Record> = records
        .iter()
        .filter(|r| {
            if r.file.is_empty() {
                r.kind == "intent" && r.tags.contains(&tag)
            } else {
                files.contains(&r.file)
            }
        })
        .collect();
    let intents: Vec<&Record> = mine
        .iter()
        .copied()
        .filter(|r| r.kind == "intent")
        .filter(|r| {
            let tagged: Vec<&String> = r.tags.iter().filter(|t| t.starts_with("slice:")).collect();
            tagged.is_empty() || tagged.contains(&&tag)
        })
        .collect();
    let claims = mine.into_iter().filter(|r| r.kind != "intent").collect();
    (intents, claims)
}

/// A slice's PR fields.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fields {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    /// sha256 of every input read
    pub inputs: String,
}

/// Claim kinds that put a label on the PR while open.
const LABELLED: [&str; 3] = ["blocker", "fail", "concern"];

fn short(id: &str) -> &str {
    &id[..id.len().min(12)]
}

/// The named selectors a slice `selects`, as its PR shows them: each selector's file with its
/// resolution (the lock's record), and the slice's pressure rows ([`crate::pressure`]).
#[derive(Debug, Clone, Default)]
pub struct Selected {
    pub selectors: Vec<(crate::selector::Selector, crate::selector::Record)>,
    pub pressure: Vec<crate::pressure::Row>,
}

/// What it contains: one named selector's name, record, side, the spans it resolved to and its
/// queries.
fn selector_section(s: &crate::selector::Selector, r: &crate::selector::Record) -> String {
    let mut out = format!(
        "### `{}`\n\nRecord `{}` · side {} · {}",
        s.name,
        short(&s.record),
        s.side.name(),
        r.summary()
    );
    if !r.spans.is_empty() {
        let spans: Vec<String> = r.spans.iter().map(|x| format!("`{x}`")).collect();
        out += &format!(": {}", spans.join(" "));
    }
    out += "\n\n";
    for x in &s.finds {
        out += &format!("{}, {}", x.engine, x.lang.name());
        if !x.paths.is_empty() {
            let paths: Vec<String> = x.paths.iter().map(|p| format!("`{p}`")).collect();
            out += &format!(", paths {}", paths.join(" "));
        }
        out += &format!(":\n\n```\n{}\n```\n\n", x.query.trim_end());
    }
    out
}

/// The PR fields of `slice`, or `None` when it has no intent record (it is held).
/// `take` is the slice's selectors, `sel` its named selectors, `f` what they resolve to (its files
/// and added tests).
pub fn render(
    slice: &str,
    take: &[String],
    sel: &Selected,
    f: &Facts,
    place: &Place,
    records: &[Record],
) -> Option<Fields> {
    let files: Vec<String> = f.files.iter().map(|s| s.path.clone()).collect();
    let (intents, claims) = for_slice(slice, &files, records);
    let first = intents.first()?;
    // what changed since the last serve: grew, shrank, vanished, overlap
    let since: Vec<&crate::pressure::Row> =
        sel.pressure.iter().filter(|r| r.signal.since()).collect();
    let mut inputs = serde_json::json!({
        "renderer": RENDERER,
        "slice": slice,
        "take": take,
        "place": [place.n, place.m],
        "into": place.into,
        "above": place.above,
        "files": f.files,
        "tests": f.tests,
        "intents": intents,
        "claims": claims,
    });
    // a slice that selects also renders from its selector files, their resolutions (the lock's
    // entries) and its pressure; one that only takes hashes as before
    if !sel.selectors.is_empty() {
        inputs["selectors"] = serde_json::json!(
            sel.selectors
                .iter()
                .map(|(s, r)| serde_json::json!({
                    "name": s.name,
                    "file_sha256": s.file_sha256,
                    "spans": r.spans,
                    "lines": r.lines,
                }))
                .collect::<Vec<_>>()
        );
        inputs["since"] = serde_json::json!(since);
    }
    let inputs = crate::pins::sha256(&inputs.to_string());
    let mut b = String::from("## Why\n\n");
    for r in &intents {
        b += &format!("{}\n\n", r.summary);
        if !r.detail.is_empty() {
            b += &format!("{}\n\n", r.detail);
        }
        b += &format!(
            "<sub>intent `{}` on `{}`{}</sub>\n\n",
            short(&r.id),
            r.subject,
            if r.r#ref.is_empty() {
                String::new()
            } else {
                format!(" · {}", r.r#ref)
            }
        );
    }
    b += "## Claims\n\n";
    if claims.is_empty() {
        b += "No qualifier records on this slice's files beyond its intent.\n";
    } else {
        for r in &claims {
            b += &format!(
                "- **{}**: {} · `{}` · record `{}`",
                r.kind,
                r.summary,
                r.subject,
                short(&r.id)
            );
            if !r.r#ref.is_empty() {
                b += &format!(" · {}", r.r#ref);
            }
            b += "\n";
        }
    }
    b += "\n## Selectors\n\n";
    if sel.selectors.is_empty() {
        for t in take {
            b += &format!("- `{t}`\n");
        }
    } else {
        for (s, r) in &sel.selectors {
            b += &selector_section(s, r);
        }
        if !take.is_empty() {
            b += "### take\n\n";
            for t in take {
                b += &format!("- `{t}`\n");
            }
            b += "\n";
        }
        b += "## Since the last serve\n\n";
        if since.is_empty() {
            b += "Nothing grew, shrank, vanished or overlapped since the last iced lock.\n";
        }
        for r in &since {
            b += &format!("{}\n", r.markdown());
        }
    }
    b += &crate::derive::sections(f, place);
    b += &format!(
        "\n<!-- {RENDERER} inputs sha256:{inputs}: rendered by cake serve pr from this slice's qualifier records and selectors; change those, not this text -->\n"
    );
    let mut labels = vec!["cake".to_string()];
    for k in LABELLED {
        if claims.iter().any(|r| r.kind == k) {
            labels.push(format!("qual:{k}"));
        }
    }
    Some(Fields {
        title: first.summary.clone(),
        body: b,
        labels,
        inputs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::{FileStat, Test};

    fn line(id: &str, subject: &str, kind: &str, summary: &str, extra: &str) -> String {
        format!(
            r#"{{"metabox":"1","type":"annotation","subject":"{subject}","issuer":"seat:x","created_at":"2026-12-02T00:00:0{}Z","id":"{id}","body":{{"kind":"{kind}","summary":"{summary}"{extra}}}}}"#,
            id.len() % 10
        )
    }

    fn facts(files: &[&str]) -> Facts {
        Facts {
            slice: "s".into(),
            commits: vec![],
            files: files
                .iter()
                .map(|p| FileStat {
                    path: p.to_string(),
                    added: Some(1),
                    deleted: Some(0),
                })
                .collect(),
            tests: vec![Test {
                name: "it_works".into(),
                file: "t.rs".into(),
            }],
        }
    }

    /// No named selectors: a slice that only `take`s.
    fn none() -> Selected {
        Selected::default()
    }

    fn place() -> Place {
        Place {
            n: 1,
            m: 2,
            into: "main".into(),
            above: None,
        }
    }

    #[test]
    fn spans_come_off_the_subject() {
        assert_eq!(file_of("src/a.rs:42"), "src/a.rs");
        assert_eq!(file_of("src/a.rs:42:58"), "src/a.rs");
        assert_eq!(file_of("flake.nix"), "flake.nix");
    }

    #[test]
    fn superseded_and_resolved_records_are_gone() {
        let text = [
            line("aaaa1", "a.rs", "concern", "slow", ""),
            line(
                "bbbb22",
                "a.rs",
                "resolve",
                "fixed",
                r#","supersedes":"aaaa1""#,
            ),
            line("cccc333", "a.rs:3", "pass", "fast now", ""),
            "not json".to_string(),
        ]
        .join("\n");
        let rs = parse(&text);
        assert_eq!(
            rs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["cccc333"]
        );
        assert_eq!(rs[0].file, "a.rs");
    }

    #[test]
    fn a_slice_without_an_intent_is_not_rendered() {
        let rs = parse(&line("cccc333", "a.rs", "pass", "fast", ""));
        assert!(render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).is_none());
    }

    #[test]
    fn the_intent_is_the_title_and_why_and_claims_carry_their_record() {
        let rs = parse(
            &[
                line(
                    "int1",
                    "a.rs:1",
                    "intent",
                    "Parse faster",
                    r#","detail":"Bobby asked.""#,
                ),
                line("pass22", "a.rs", "pass", "bench 2x", r#","ref":"git:abc""#),
                line("con333", "a.rs", "concern", "no fuzzing", ""),
                line("other4444", "b.rs", "intent", "Not mine", ""),
            ]
            .join("\n"),
        );
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "Parse faster");
        assert!(
            f.body.starts_with("## Why\n\nParse faster\n\nBobby asked."),
            "{}",
            f.body
        );
        assert!(
            f.body
                .contains("- **pass**: bench 2x · `a.rs` · record `pass22` · git:abc")
        );
        assert!(f.body.contains("- **concern**: no fuzzing"));
        assert!(!f.body.contains("Not mine"));
        assert!(f.body.contains("- `a.rs`"));
        assert!(
            f.body
                .contains(&format!("{RENDERER} inputs sha256:{}", f.inputs))
        );
        assert_eq!(f.labels, ["cake", "qual:concern"]);
    }

    #[test]
    fn an_intent_tagged_for_another_slice_is_not_this_ones() {
        let rs = parse(&line(
            "int1",
            "a.rs",
            "intent",
            "For t",
            r#","tags":["slice:t"]"#,
        ));
        assert!(render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).is_none());
        assert!(render("t", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).is_some());
    }

    #[test]
    fn the_same_inputs_render_the_same_text_and_a_changed_record_changes_the_hash() {
        let a = parse(&line("int1", "a.rs", "intent", "One", ""));
        let b = parse(&line("int1", "a.rs", "intent", "Two", ""));
        let r =
            |rs: &[Record]| render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), rs).unwrap();
        assert_eq!(r(&a), r(&a));
        assert_ne!(r(&a).inputs, r(&b).inputs);
    }

    const MAP: &str = r#"{"generated":"2026-12-02T00:00:00Z","slices":[
      {"repo":"o/r","slice":"s","node":"goal:g","week":"cycle-2026-11-30","owner":"R",
       "intent":{"title":"Isolated testing","goalTitle":"Isolated testing setup","step":"Land the setup."},
       "refs":[{"kind":"slice","url":"file:///x/pr.toml","label":"Slice s"},{"kind":"facto","url":"https://hub/goal/g","label":"Hub goal page"}]},
      {"repo":"o/other","slice":"t","node":"goal:h","intent":{"title":"Elsewhere"}}]}"#;

    #[test]
    fn a_cycle_node_is_the_intent_of_the_slice_it_maps_and_an_unmapped_slice_is_held() {
        let rs = from_cycle_map(MAP, "o/r").unwrap();
        assert_eq!(rs.len(), 1, "the other repo's slice is not this repo's");
        // no file in the slice carries the record: it is about the slice itself
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "Isolated testing");
        assert!(f.body.starts_with("## Why\n\nIsolated testing\n\nLand the setup.\n\ncycle goal: Isolated testing setup · week: cycle-2026-11-30 · owner: R\n"), "{}", f.body);
        assert!(
            f.body
                .contains("intent `goal:g#s` on `goal:g` · [Hub goal page](https://hub/goal/g)"),
            "{}",
            f.body
        );
        assert!(
            !f.body.contains("file://"),
            "local paths stay out of the PR"
        );
        assert!(render("u", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).is_none());
        assert_eq!(from_cycle_map(MAP, "").unwrap().len(), 2);
    }
}
