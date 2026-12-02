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
//! - every other kind (`pass`, `fail`, `concern`, `blocker`, …): a claim, one plain sentence.
//!
//! Records superseded by a later one (`supersedes`) are gone; a `resolve` closes the one it
//! supersedes and is not itself a claim.
//!
//! Title and body are for people (Bobby, 2026-12-02: "readable in a minute tops"): at most
//! [`MAX_WORDS`] words, and text with a hash, an HTML comment or a record id in it is left out and
//! counted, never printed. The hash of every input ([`Fields::inputs`]) stays out of both: a stale
//! PR is one whose text differs from the text rendered now, which is what `--update` compares.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::derive::{Facts, Place};
use crate::tree::git;

/// Bump when the rendering changes, so every inputs hash changes with it.
pub const RENDERER: &str = "cake-pr/2";

/// The longest a body gets.
pub const MAX_WORDS: usize = 150;

fn words(s: &str) -> usize {
    s.split_whitespace().count()
}

/// Is `text` for people: no HTML comment, no hash, and none of `ids` (record ids)?
pub fn human(text: &str, ids: &[&str]) -> bool {
    if text.contains("<!--") || text.contains("sha256:") {
        return false;
    }
    if ids.iter().any(|i| i.len() >= 6 && text.contains(i)) {
        return false;
    }
    // seven or more hex digits with both a digit and a letter: a commit or content hash
    !text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| {
        w.len() >= 7
            && w.chars().all(|c| c.is_ascii_hexdigit())
            && w.chars().any(|c| c.is_ascii_digit())
            && w.chars().any(|c| c.is_ascii_alphabetic())
    })
}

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
    /// the cycle goal an intent serves: the stack's name
    pub goal: String,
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
            goal: String::new(),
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
/// step the why, its goal the stack's name. The record is about the slice, not a file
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
        let detail = str_of(&intent, "step");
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
            goal: str_of(&intent, "goalTitle").trim().to_string(),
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

/// How a claim reads, worst first: (kind, the words before its summary).
const READS: [(&str, &str); 4] = [
    ("blocker", "Blocked"),
    ("fail", "Failing"),
    ("concern", "Open concern"),
    ("pass", "Proven"),
];

/// The title and the stack (cycle goal) of `slice`, or `None` when it has no intent record.
pub fn name(slice: &str, f: &Facts, records: &[Record]) -> Option<(String, String)> {
    let files: Vec<String> = f.files.iter().map(|s| s.path.clone()).collect();
    let (intents, _) = for_slice(slice, &files, records);
    let title = intents.first()?.summary.clone();
    let goal = intents
        .iter()
        .map(|r| r.goal.clone())
        .find(|g| !g.is_empty());
    Some((title, goal.unwrap_or_default()))
}

fn sentence(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.ends_with(['.', '!', '?']) {
        s
    } else {
        s + "."
    }
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// The PR fields of `slice`, or `None` when it has no intent record (it is held).
/// `take` is the slice's selectors, `f` what they resolve to (its files and added tests).
pub fn render(
    slice: &str,
    take: &[String],
    f: &Facts,
    place: &Place,
    records: &[Record],
) -> Option<Fields> {
    let files: Vec<String> = f.files.iter().map(|s| s.path.clone()).collect();
    let (intents, claims) = for_slice(slice, &files, records);
    let first = intents.first()?;
    let inputs = crate::pins::sha256(
        &serde_json::json!({
            "renderer": RENDERER,
            "slice": slice,
            "take": take,
            "into": place.into,
            "stack": place.stack,
            "below": place.below,
            "above": place.above_title,
            "files": f.files,
            "tests": f.tests,
            "intents": intents,
            "claims": claims,
        })
        .to_string(),
    );
    let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
    // a title that is not for people cannot be served: the slice is held like one with no intent
    if !human(&first.summary, &ids) {
        return None;
    }
    // what the change is, in size
    let (adds, dels) = f.files.iter().fold((0, 0), |(a, d), s| {
        (a + s.added.unwrap_or(0), d + s.deleted.unwrap_or(0))
    });
    let mut change = format!("{}, +{adds} −{dels}", plural(f.files.len(), "file"));
    if !f.tests.is_empty() {
        change += &format!("; {} added", plural(f.tests.len(), "test"));
    }
    let mut stack = vec![];
    if !place.stack.is_empty() && human(&place.stack, &ids) {
        stack.push(place.stack.clone());
    }
    if let Some(t) = place.below.as_ref().filter(|t| human(t, &ids)) {
        stack.push(format!("after “{t}”"));
    }
    if let Some(t) = place.above_title.as_ref().filter(|t| human(t, &ids)) {
        stack.push(format!("before “{t}”"));
    }
    let mut tail = format!("## Change\n\n{change}.\n");
    if !stack.is_empty() {
        tail += &format!("\n## Stack\n\n{}\n", sentence(&stack.join(", ")));
    }

    let mut b = String::from("## Why\n\n");
    // the first intent detail that is for people and leaves room for the rest
    let why = intents
        .iter()
        .map(|r| sentence(&r.detail))
        .find(|d| d != "." && human(d, &ids) && words(d) <= MAX_WORDS / 2);
    b += &why.unwrap_or_else(|| {
        "No short why is recorded: the intent record or cycle node needs one.".into()
    });
    b += "\n\n## Claims\n\n";
    let rank = |r: &Record| {
        READS
            .iter()
            .position(|(k, _)| *k == r.kind)
            .unwrap_or(READS.len())
    };
    let mut sorted = claims.clone();
    sorted.sort_by_key(|r| rank(r));
    if sorted.is_empty() {
        b += "No claim is recorded yet.\n";
    }
    let mut left_out = 0;
    for r in sorted {
        let reads = READS.get(rank(r)).map_or("Noted", |(_, w)| *w);
        let line = format!("- {reads}: {}\n", sentence(&r.summary));
        // 8 words are kept for the line that counts what was left out
        if human(&line, &ids) && words(&b) + words(&line) + words(&tail) + 8 <= MAX_WORDS {
            b += &line;
        } else {
            left_out += 1;
        }
    }
    if left_out > 0 {
        b += &format!("- {} not shown.\n", plural(left_out, "more record"));
    }
    b += "\n";
    b += &tail;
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

    fn place() -> Place {
        Place {
            into: "main".into(),
            above: None,
            stack: "Faster parsing".into(),
            below: None,
            above_title: Some("Parse in parallel".into()),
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
        assert!(render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).is_none());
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
        let f = render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "Parse faster");
        // the whole body: the title is not repeated, and no file list, test name, counter or ref
        assert_eq!(
            f.body,
            "## Why\n\nBobby asked.\n\n## Claims\n\n- Open concern: no fuzzing.\n- Proven: bench 2x.\n\n\
             ## Change\n\n1 file, +1 −0; 1 test added.\n\n\
             ## Stack\n\nFaster parsing, before “Parse in parallel”.\n"
        );
        assert_eq!(f.labels, ["cake", "qual:concern"]);
    }

    #[test]
    fn the_title_and_body_are_short_and_hold_nothing_for_machines() {
        let hash = "f54faf68af8f0724198f2a05a6d533889e65be26";
        let mut lines = vec![line(
            "intent001",
            "a.rs",
            "intent",
            "Parse faster",
            r#","detail":"Parsing is slow.""#,
        )];
        for i in 0..60 {
            let (id, summary) = (format!("record{i:03}"), format!("claim number {i} holds"));
            lines.push(line(&id, "a.rs", "pass", &summary, ""));
        }
        lines.push(line(
            "rec777",
            "a.rs",
            "fail",
            &format!("broke at {hash}"),
            "",
        ));
        lines.push(line("rec778", "a.rs", "fail", "see record005", ""));
        lines.push(line("rec779", "a.rs", "fail", "<!-- x -->", ""));
        let rs = parse(&lines.join("\n"));
        let f = render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert!(
            words(&f.body) <= MAX_WORDS,
            "{}: {}",
            words(&f.body),
            f.body
        );
        let ids: Vec<&str> = rs.iter().map(|r| r.id.as_str()).collect();
        for text in [&f.title, &f.body] {
            assert!(human(text, &ids), "{text}");
            assert!(
                !text.contains("cake-pr/") && !text.contains(&f.inputs),
                "{text}"
            );
        }
        assert!(f.body.contains("more records not shown."), "{}", f.body);
        // plain words that only look like hex are not hashes; a short hash is
        assert!(human("added a facade, 14 files, 1234567 lines", &[]));
        assert!(!human("fixed in f54faf6", &[]));
        // a title with a hash is not served: the slice is held
        let bad = parse(&line("int1", "a.rs", "intent", &format!("Pin {hash}"), ""));
        assert!(render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &bad).is_none());
    }

    #[test]
    fn an_intent_with_no_short_why_names_what_is_missing() {
        let long = "word ".repeat(MAX_WORDS);
        for detail in ["", long.as_str()] {
            let rs = parse(&line(
                "int1",
                "a.rs",
                "intent",
                "One",
                &format!(r#","detail":"{detail}""#),
            ));
            let f = render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).unwrap();
            assert!(
                f.body.starts_with("## Why\n\nNo short why is recorded"),
                "{}",
                f.body
            );
        }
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
        assert!(render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).is_none());
        assert!(render("t", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).is_some());
    }

    #[test]
    fn the_same_inputs_render_the_same_text_and_a_changed_record_changes_the_hash() {
        let a = parse(&line("int1", "a.rs", "intent", "One", ""));
        let b = parse(&line("int1", "a.rs", "intent", "Two", ""));
        let r =
            |rs: &[Record]| render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), rs).unwrap();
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
        let f = render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "Isolated testing");
        assert!(
            f.body.starts_with(
                "## Why\n\nLand the setup.\n\n## Claims\n\nNo claim is recorded yet.\n"
            ),
            "{}",
            f.body
        );
        for machine in ["file://", "goal:g", "https://", "cycle-2026"] {
            assert!(!f.body.contains(machine), "{machine}: {}", f.body);
        }
        // the goal names the stack
        assert_eq!(
            name("s", &facts(&["a.rs"]), &rs),
            Some(("Isolated testing".into(), "Isolated testing setup".into()))
        );
        assert!(render("u", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).is_none());
        assert_eq!(from_cycle_map(MAP, "").unwrap().len(), 2);
    }
}
