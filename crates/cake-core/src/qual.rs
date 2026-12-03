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
//! counted, never printed. No headers: each sentence is one record's, and ends with links to the files
//! it is about, at a fixed commit. No record, no sentence: cake's own output says so. Then one sentence
//! for the stack, and the repo's site when its plan declares one that is live. The hash of every input ([`Fields::inputs`]) stays out of both: a stale
//! PR is one whose text differs from the text rendered now, which is what `--update` compares.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::derive::{Facts, Place};
use crate::tree::git;

/// Bump when the rendering changes, so every inputs hash changes with it.
pub const RENDERER: &str = "cake-pr/3";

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
/// step the why. The record is about the slice, not a file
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
    /// what the body leaves unsaid, for cake's own output: no record says it, or its text cannot be shown
    pub missing: Vec<String>,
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

/// Links to `files`, at the commit `place` fixes each to: by file name, or by path when two share one.
fn links(files: &[&str], place: &Place) -> String {
    let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let each: Vec<String> = files
        .iter()
        .filter_map(|f| {
            let same = files.iter().filter(|g| name(g) == name(f)).count() > 1;
            let shown = if same { f.to_string() } else { name(f) };
            Some(format!("[{shown}]({})", place.link.get(*f)?))
        })
        .collect();
    if each.is_empty() {
        String::new()
    } else {
        format!(" ({})", each.join(", "))
    }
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

/// The PR title of `slice`, or `None` when it is held.
pub fn title(slice: &str, f: &Facts, records: &[Record]) -> Option<String> {
    let files: Vec<String> = f.files.iter().map(|s| s.path.clone()).collect();
    let first = for_slice(slice, &files, records).0.first()?.summary.clone();
    let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
    human(&first, &ids).then_some(first)
}

/// Where the slice is in its stack, in one sentence; empty when it stands alone.
fn stack(place: &Place) -> String {
    match (&place.below, place.carries.join(" and ")) {
        (None, up) if up.is_empty() => String::new(),
        (None, up) => format!("Carries {up}."),
        (Some(b), up) if up.is_empty() => format!("Stands on {b}."),
        (Some(b), up) => format!("Stands on {b}, carries {up}."),
    }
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
            "links": place.link,
            "stack": stack(place),
            "site": place.site,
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
    let rank = |r: &Record| {
        READS
            .iter()
            .position(|(k, _)| *k == r.kind)
            .unwrap_or(READS.len())
    };
    let mut sorted = claims.clone();
    sorted.sort_by_key(|r| rank(r));
    let whys = intents
        .iter()
        .filter(|r| !r.detail.is_empty())
        .map(|r| (sentence(&r.detail), r.file.as_str()));
    let proofs = sorted.iter().map(|r| {
        let reads = READS.get(rank(r)).map_or("Noted", |(_, w)| *w);
        let text = format!("{reads}: {}", sentence(&r.summary));
        (text, r.file.as_str())
    });
    // a sentence several records share is said once, with every file they are about
    let mut said: Vec<(String, Vec<&str>)> = vec![];
    for (text, file) in whys.chain(proofs) {
        let at = said.iter().position(|(t, _)| *t == text);
        let at = at.unwrap_or_else(|| {
            said.push((text, vec![]));
            said.len() - 1
        });
        if !file.is_empty() && !said[at].1.contains(&file) {
            said[at].1.push(file);
        }
    }
    let mut missing = vec![];
    if intents.iter().all(|r| r.detail.is_empty()) {
        missing.push("no why is recorded (the detail of an intent record)".to_string());
    }
    if claims.is_empty() {
        missing.push("no claim is recorded".to_string());
    }
    let mut b = String::new();
    let mut left_out = 0;
    for (text, files) in &said {
        let line = format!("{text}{}\n", links(files, place));
        if !human(text, &ids) || words(&b) + words(&line) > MAX_WORDS {
            left_out += 1;
            continue;
        }
        if !b.is_empty() {
            b += "\n";
        }
        b += &line;
    }
    if left_out > 0 {
        missing.push(format!("{} not shown", plural(left_out, "sentence")));
    }
    for line in [stack(place), place.site.clone().unwrap_or_default()] {
        if !line.is_empty() {
            b = if b.is_empty() { line + "\n" } else { format!("{b}\n{line}\n") };
        }
    }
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
        missing,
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
            link: [("a.rs".to_string(), "https://h/a.rs".to_string())].into(),
            ..Place::default()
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
            "Bobby asked. ([a.rs](https://h/a.rs))\n\n\
             Open concern: no fuzzing. ([a.rs](https://h/a.rs))\n\n\
             Proven: bench 2x. ([a.rs](https://h/a.rs))\n"
        );
        assert_eq!(f.labels, ["cake", "qual:concern"]);
        assert!(f.missing.is_empty(), "{:?}", f.missing);
    }

    #[test]
    fn a_sentence_is_said_once_with_a_link_to_each_file_it_is_about() {
        let why = r#","detail":"It is slow.""#;
        let files = ["x/a.rs", "y/a.rs", "t.rs", "gone.rs"];
        let lines: Vec<String> = files
            .iter()
            .enumerate()
            .map(|(i, f)| line(&format!("int{}", "0".repeat(i)), f, "intent", "Faster", why))
            .collect();
        let mut p = place();
        p.link = ["x/a.rs", "y/a.rs", "t.rs"]
            .map(|f| (f.to_string(), format!("https://h/{f}")))
            .into();
        let f = render("s", &[], &facts(&files), &p, &parse(&lines.join("\n"))).unwrap();
        assert_eq!(
            f.body,
            "It is slow. ([x/a.rs](https://h/x/a.rs), [y/a.rs](https://h/y/a.rs), [t.rs](https://h/t.rs))\n"
        );
        assert_eq!(f.missing, ["no claim is recorded"]);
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
        assert!(!f.body.contains("not shown"), "{}", f.body);
        assert!(f.missing.iter().any(|m| m.contains("sentences not shown")), "{:?}", f.missing);
        // plain words that only look like hex are not hashes; a short hash is
        assert!(human("added a facade, 14 files, 1234567 lines", &[]));
        assert!(!human("fixed in f54faf6", &[]));
        // a title with a hash is not served: the slice is held
        let bad = parse(&line("int1", "a.rs", "intent", &format!("Pin {hash}"), ""));
        assert!(render("s", &["a.rs".into()], &facts(&["a.rs"]), &place(), &bad).is_none());
    }

    #[test]
    fn an_intent_with_no_short_why_has_no_sentence_and_cake_says_what_is_missing() {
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
            assert_eq!(f.body, "");
            let said = if detail.is_empty() { "no why is recorded" } else { "1 sentence not shown" };
            assert!(f.missing.iter().any(|m| m.contains(said)), "{:?}", f.missing);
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
        // a record about no file has no link
        assert_eq!(f.body, "Land the setup.\n");
        for machine in ["file://", "goal:g", "https://", "cycle-2026"] {
            assert!(!f.body.contains(machine), "{machine}: {}", f.body);
        }
        assert!(render("u", &["a.rs".into()], &facts(&["a.rs"]), &place(), &rs).is_none());
        assert_eq!(from_cycle_map(MAP, "").unwrap().len(), 2);
    }
}
