//! A slice's PR fields, rendered from its qualifier records and its selectors, and nothing else
//! (Bobby, 2026-12-02: "derived from qualifier and selectors"; "structured helpful provable and
//! cache bustable").
//!
//! Qualifier records are the `.qual` files (JSONL, one record a line) that `qualifier record` writes
//! next to the code. They ride on the wip and are never served as files (they are in the fridge's
//! `never`), so they are read from the wip's tree. A slice's records are the open annotations
//! tagged `slice:<id>` ([`for_slice`]). Among them:
//! - `intent`: why the slice exists. Its summary is the PR title, its detail the body's why. A
//!   slice with no intent record is not rendered: it is held, and serve names it.
//!   With no intent tagged for the slice, an untagged one on a file it changes is its intent.
//!   Several intents: the earliest is the title, all are the why.
//! - every other kind (`pass`, `fail`, `concern`, `blocker`, …): a claim, one line under the why.
//!
//! Records superseded by a later one (`supersedes`) are gone; a `resolve` closes the one it
//! supersedes and is not itself a claim.
//!
//! The body is for a person reading it in a minute (Bobby, 2026-12-02: "readable in a minute
//! tops", "nothing in the description or title that isn't for human"): the why first, then the
//! claims, at most [`WORDS`] words, with no headers, no title repeated, no stack counter, no file
//! table or test list (GitHub shows those), and no hashes, record ids or hidden comments. The hash
//! of every input the rendering read is [`Fields::inputs`], kept out of the text.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::derive::{Facts, Place};
use crate::tree::git;

/// Bump when the rendering changes, so every body renders anew.
pub const RENDERER: &str = "cake-pr/3";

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
    /// The full 40-hex id of the commit the record was read at ([`read`]): with `id`, the pinned
    /// pair a derivation cites, so a later edit or supersession never re-resolves it. `None` for a
    /// record that is not a qual (a cycle map's intent).
    pub at: Option<String>,
    /// the wip lines the record is about (first, last), from its `span`, else its subject's
    /// `:42` / `:42:58`; `None` when it is about the whole file
    pub span: Option<(usize, usize)>,
}

/// `path:42` -> (42, 42), `path:42:58` -> (42, 58), anything else -> `None`.
fn span_of_subject(subject: &str) -> Option<(usize, usize)> {
    let (head, last) = subject.rsplit_once(':')?;
    let last: usize = last.parse().ok()?;
    match head.rsplit_once(':').map(|(_, f)| f.parse::<usize>()) {
        Some(Ok(first)) => Some((first, last)),
        _ => Some((last, last)),
    }
}

/// A body's `span` (`{"start": {"line": 39}, "end": {"line": 55}}`) -> (39, 55).
fn span_of_body(body: &serde_json::Value) -> Option<(usize, usize)> {
    let line = |k: &str| {
        body.get("span")?
            .get(k)?
            .get("line")?
            .as_u64()
            .map(|n| n as usize)
    };
    let start = line("start")?;
    Some((start, line("end").unwrap_or(start)))
}

/// Words a purpose slug leaves out: they join the words that name the purpose.
const SMALL: [&str; 24] = [
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "for", "from", "has", "have", "in",
    "is", "it", "its", "of", "on", "or", "the", "their", "to", "with",
];

/// An intent's purpose slug, the id a slice derived from it has: the summary's first five
/// purpose words, lowercase, joined by `-`. A conventional-commit prefix (`feat(shell): `) is a
/// kind of change, not a purpose, and is left out; so are bare numbers (an ordinal, a migration
/// number), which say where, not why.
pub fn purpose_slug(summary: &str) -> String {
    let s = summary.trim();
    let s = match s.split_once(": ") {
        Some((head, rest))
            if head.len() <= 30
                && head.starts_with(|c: char| c.is_ascii_lowercase())
                && !head.contains(' ') =>
        {
            rest
        }
        _ => s,
    };
    s.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty() && !w.chars().all(|c| c.is_ascii_digit()))
        .filter(|w| !SMALL.contains(&w.as_str()))
        .take(5)
        .collect::<Vec<_>>()
        .join("-")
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
            span: span_of_body(&body).or_else(|| span_of_subject(&subject)),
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
            at: None,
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

/// Every `.qual` file's records in `tree` (a commit or tree id of `repo`), each pinned (`at`) to
/// the commit that wrote its line (`git blame`): that commit holds the record, and a later wip
/// commit that leaves the line alone leaves the pin alone. `tree` naming no commit pins nothing
/// (`at` empty), which [`verify_pins`] refuses.
pub fn read(repo: &Path, tree: &str) -> Result<Vec<Record>> {
    let commit = git(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{tree}^{{commit}}")],
        &[],
        None,
    )
    .map(|s| s.trim().to_string())
    .unwrap_or_default();
    let mut wrote: std::collections::HashMap<String, String> = Default::default();
    if !commit.is_empty() {
        for name in qual_files(repo, tree)? {
            let blame = git(
                repo,
                &["blame", "--line-porcelain", &commit, "--", &name],
                &[],
                None,
            )?;
            let mut sha = String::new();
            for l in blame.lines() {
                if let Some(content) = l.strip_prefix('\t') {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(content) {
                        let id = str_of(&v, "id");
                        if !id.is_empty() {
                            wrote.insert(id, sha.clone());
                        }
                    }
                } else if let Some(first) = l.split(' ').next()
                    && first.len() == 40
                    && first.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    sha = first.to_string();
                }
            }
        }
    }
    let mut out = read_unpinned(repo, tree)?;
    for r in &mut out {
        r.at = Some(wrote.get(&r.id).cloned().unwrap_or_default());
    }
    Ok(out)
}

fn qual_files(repo: &Path, tree: &str) -> Result<Vec<String>> {
    Ok(git(repo, &["ls-tree", "-r", "--name-only", tree], &[], None)?
        .lines()
        .filter(|n| *n == ".qual" || n.ends_with("/.qual"))
        .map(str::to_string)
        .collect())
}

/// A pinned qual reference: the record's id and the full id of the commit it was read at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pin {
    pub id: String,
    pub sha: String,
}

/// The pinned pairs of the quals among `records` (a cycle map's intents are not quals).
pub fn pins(records: &[&Record]) -> Vec<Pin> {
    records
        .iter()
        .filter_map(|r| {
            r.at.as_ref().map(|sha| Pin {
                id: r.id.clone(),
                sha: sha.clone(),
            })
        })
        .collect()
}

/// Every pin cites a full 40-hex commit id of `repo` whose `.qual` files hold a record with that
/// id; otherwise the derivation is refused, naming the pin. A pin is never re-resolved: a record
/// superseded later is a new derivation with a new pin.
pub fn verify_pins(repo: &Path, pins: &[Pin]) -> Result<()> {
    let mut bad = vec![];
    for p in pins {
        let hex = p.sha.len() == 40 && p.sha.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex {
            bad.push(format!(
                "{}: no commit id (\"{}\"); a qual is cited as (record id, full commit id)",
                p.id, p.sha
            ));
            continue;
        }
        let held = read_unpinned(repo, &p.sha)
            .map(|rs| rs.iter().any(|r| r.id == p.id))
            .unwrap_or(false);
        if !held {
            bad.push(format!("{}@{}: that commit holds no record {}", p.id, p.sha, p.id));
        }
    }
    if !bad.is_empty() {
        anyhow::bail!("unpinned qual reference(s), nothing derived:\n{}", bad.join("\n"));
    }
    Ok(())
}

/// Changeling's permalink for a pinned qual: `{base}/gh/{owner}/{repo}/qual/{id}@{sha}`.
pub fn permalink(base: &str, repo: &str, pin: &Pin) -> String {
    format!(
        "{}/gh/{repo}/qual/{}@{}",
        base.trim_end_matches('/'),
        pin.id,
        pin.sha
    )
}

fn read_unpinned(repo: &Path, tree: &str) -> Result<Vec<Record>> {
    let mut text = String::new();
    for name in qual_files(repo, tree)? {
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
            at: None,
            span: None,
        });
    }
    Ok(out)
}

/// The records of `slice`: its intents, then its claims.
///
/// A claim is the slice's only when it is tagged `slice:<id>`, whatever file it is about: a record
/// on a file the slice happens to change is about that file's history, not this slice (on a big
/// file that is dozens of old, unrelated claims). The intents are the ones tagged `slice:<id>`, the
/// ones tagged `quality:<id>` (a slice [`crate::plan::from_intents`] derived) and the ones whose
/// [`purpose_slug`] is the slice's id; when none is, the untagged intents on the files the slice changes.
pub fn for_slice<'a>(
    slice: &str,
    files: &[String],
    records: &'a [Record],
) -> (Vec<&'a Record>, Vec<&'a Record>) {
    let tag = format!("slice:{slice}");
    let quality = format!("quality:{slice}");
    let tagged = |r: &Record| r.tags.contains(&tag);
    let mut intents: Vec<&Record> = records
        .iter()
        .filter(|r| {
            r.kind == "intent"
                && (tagged(r) || r.tags.contains(&quality) || purpose_slug(&r.summary) == slice)
        })
        .collect();
    if intents.is_empty() {
        intents = records
            .iter()
            .filter(|r| {
                r.kind == "intent"
                    && !r.file.is_empty()
                    && files.contains(&r.file)
                    && !r.tags.iter().any(|t| t.starts_with("slice:"))
            })
            .collect();
    }
    let claims = records
        .iter()
        .filter(|r| r.kind != "intent" && tagged(r))
        .collect();
    (intents, claims)
}

/// A slice's PR fields.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fields {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    /// sha256 of every input read; never in the title or body
    pub inputs: String,
    /// the pinned (record id, commit id) pairs of the quals it was derived from
    pub pins: Vec<Pin>,
}

/// Claim kinds that put a label on the PR while open, and come first in the body, in this order:
/// what stops the merge first.
const LABELLED: [&str; 3] = ["blocker", "fail", "concern"];

/// Claim kinds that report a check's result (`pass`, `fail`): they label the PR but are proof,
/// not a quality, so the body never prints them.
const PROOF: [&str; 2] = ["pass", "fail"];

/// The most words a body has: readable in a minute.
pub const WORDS: usize = 150;

/// The named selectors a slice `selects`: each selector's file with its resolution (the lock's
/// record), and the slice's pressure rows ([`crate::pressure`]). They feed [`Fields::inputs`], so a
/// changed selector or a new pressure row renders anew; the body does not print them.
#[derive(Debug, Clone, Default)]
pub struct Selected {
    pub selectors: Vec<(crate::selector::Selector, crate::selector::Record)>,
    pub pressure: Vec<crate::pressure::Row>,
}

fn words(s: &str) -> usize {
    s.split_whitespace().count()
}

/// `text`'s sentences, each with its end mark: split after `.`, `?` or `!` followed by space.
fn sentences(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut chars = text.split_whitespace().peekable();
    while let Some(w) = chars.next() {
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur += w;
        if w.ends_with(['.', '?', '!']) || chars.peek().is_none() {
            out.push(std::mem::take(&mut cur));
        }
    }
    out
}

/// The first `n` words of `s`, with an ellipsis when it is cut.
fn first_words(s: &str, n: usize) -> String {
    let w: Vec<&str> = s.split_whitespace().collect();
    if w.len() <= n {
        return w.join(" ");
    }
    format!("{}…", w[..n].join(" "))
}

/// A record's `ref` when a person can follow it: a web link (or the markdown links a cycle map
/// gives); `git:<sha>` and local paths are not for people.
fn link(r: &str) -> Option<&str> {
    let r = r.trim();
    (r.starts_with("https://") || r.starts_with("http://") || r.contains("](http")).then_some(r)
}

/// `concern` -> `Concern`.
fn kind_word(k: &str) -> String {
    let mut c = k.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The body: the why (the intents' details, the first one's summary being the title), then one
/// line per claim, within [`WORDS`].
fn body(intents: &[&Record], claims: &[&Record]) -> String {
    // the why's paragraphs: the first intent's detail; a later intent's summary and detail
    let mut why: Vec<String> = vec![];
    for (i, r) in intents.iter().enumerate() {
        let mut p = if i == 0 {
            String::new()
        } else {
            r.summary.clone()
        };
        if !r.detail.is_empty() {
            if !p.is_empty() {
                p += " ";
            }
            p += &r.detail;
        }
        why.extend(p.split("\n\n").map(str::trim).filter(|x| !x.is_empty()).map(str::to_string));
        if let Some(l) = link(&r.r#ref) {
            why.push(l.to_string());
        }
    }
    let mut ranked: Vec<&Record> = claims
        .iter()
        .copied()
        .filter(|r| !PROOF.contains(&r.kind.as_str()))
        .collect();
    ranked.sort_by_key(|r| {
        LABELLED
            .iter()
            .position(|k| *k == r.kind)
            .unwrap_or(LABELLED.len())
    });
    let lines: Vec<String> = ranked
        .iter()
        .map(|r| match link(&r.r#ref) {
            Some(l) => format!("- {}: {} ({l})", kind_word(&r.kind), r.summary),
            None => format!("- {}: {}", kind_word(&r.kind), r.summary),
        })
        .collect();
    // the why keeps at least half the words when there are claims to make room for
    let claim_words: usize = lines.iter().map(|l| words(l)).sum();
    let why_budget = WORDS - claim_words.min(WORDS / 2);
    let mut used = 0;
    let mut kept: Vec<String> = vec![];
    'why: for p in &why {
        let mut para = String::new();
        for s in sentences(p) {
            let n = words(&s);
            if used + n > why_budget {
                if used == 0 {
                    // one sentence longer than the budget: its first words
                    para = first_words(&s, why_budget);
                    used = why_budget;
                }
                if !para.is_empty() {
                    kept.push(para);
                }
                break 'why;
            }
            if !para.is_empty() {
                para.push(' ');
            }
            para += &s;
            used += n;
        }
        if !para.is_empty() {
            kept.push(para);
        }
    }
    let mut b = kept.join("\n\n");
    let mut shown = vec![];
    for (i, l) in lines.iter().enumerate() {
        let left = lines.len() - i - 1;
        // room for this line, and for the "more" line when others would be left out
        let more = if left > 0 { 6 } else { 0 };
        let n = words(l);
        if used + n + more > WORDS {
            break;
        }
        shown.push(l.clone());
        used += n;
    }
    let hidden = lines.len() - shown.len();
    if hidden > 0 {
        shown.push(format!(
            "- {hidden} more {} on this slice.",
            if hidden == 1 { "claim" } else { "claims" }
        ));
    }
    if !shown.is_empty() {
        if !b.is_empty() {
            b += "\n\n";
        }
        b += &shown.join("\n");
    }
    b + "\n"
}

/// The PR fields of `slice`, or `None` when it has no intent record (it is held).
/// `take` is the slice's selectors, `sel` its named selectors, `f` what they resolve to (its files
/// and added tests); with the place, they are hashed into [`Fields::inputs`], not printed.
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
    // a slice that selects also hashes its selector files, their resolutions (the lock's entries)
    // and its pressure; one that only takes hashes as before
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
    let mut labels = vec!["cake".to_string()];
    for k in LABELLED {
        if claims.iter().any(|r| r.kind == k) {
            labels.push(format!("qual:{k}"));
        }
    }
    let used: Vec<&Record> = intents.iter().chain(claims.iter()).copied().collect();
    Some(Fields {
        title: first.summary.clone(),
        body: body(&intents, &claims),
        labels,
        inputs,
        pins: pins(&used),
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

    /// What a body never carries: the title again, headers, hidden comments, hashes, record ids,
    /// `git:` refs, a stack counter, a file table or a test list.
    fn for_people(f: &Fields) {
        let b = &f.body;
        for no in ["##", "<!--", "sha256", "git:", " of 2", "1/2", "| File", "it_works", "slice:", ".rs", "Proves", "Verified", "Pass:", "Fail:"] {
            assert!(!b.contains(no), "{no:?} in:\n{b}");
        }
        assert!(
            !b.lines().any(|l| l.trim_start_matches(['#', '>', '*', ' ']).starts_with(&f.title)),
            "a line repeats the title in:\n{b}"
        );
        assert!(!b.contains(&f.inputs), "the inputs hash is in:\n{b}");
        assert!(words(b) <= WORDS, "{} words:\n{b}", words(b));
    }

    #[test]
    fn a_body_never_names_a_path_a_test_or_a_check_result() {
        let tag = r#","tags":["slice:s"]"#;
        let rs = parse(
            &[
                line("int111", "a.rs", "intent", "Parse faster", r#","detail":"Large files open at once.""#),
                line("p1", "a.rs", "pass", "cargo test parse_fast ok", tag),
                line("f1", "a.rs", "fail", "tests/parse.rs red in CI", tag),
                line("c1", "a.rs", "concern", "no fuzzing", tag),
            ]
            .join("\n"),
        );
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        for_people(&f);
        for no in ["cargo", "parse_fast", "tests/", "CI", "red"] {
            assert!(!f.body.contains(no), "{no:?} in:\n{}", f.body);
        }
        assert!(f.body.contains("Concern: no fuzzing"), "{}", f.body);
        // a failing check still labels the PR; it is just not in the words
        assert!(f.labels.contains(&"qual:fail".to_string()), "{:?}", f.labels);
    }

    #[test]
    fn the_intent_is_the_title_and_its_detail_the_why_then_the_slices_claims() {
        let rs = parse(
            &[
                line(
                    "int1",
                    "a.rs:1",
                    "intent",
                    "Parse faster",
                    r#","detail":"Bobby asked.","tags":["slice:s"]"#,
                ),
                line(
                    "pass22",
                    "a.rs",
                    "pass",
                    "bench 2x",
                    r#","ref":"git:abc","tags":["slice:s"]"#,
                ),
                line(
                    "con333",
                    "a.rs",
                    "concern",
                    "no fuzzing",
                    r#","ref":"https://x/1","tags":["slice:s"]"#,
                ),
                line("other4444", "b.rs", "intent", "Not mine", ""),
            ]
            .join("\n"),
        );
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "Parse faster");
        // the why first, then the claims, what stops the merge first; a web ref is a link
        assert_eq!(
            f.body,
            "Bobby asked.\n\n- Concern: no fuzzing (https://x/1)\n"
        );
        for_people(&f);
        assert!(!f.body.contains("pass22") && !f.body.contains("con333"));
        assert_eq!(f.labels, ["cake", "qual:concern"]);
    }

    #[test]
    fn only_records_tagged_for_the_slice_are_its_claims() {
        let rs = parse(
            &[
                line("int1", "a.rs", "intent", "Do it", r#","detail":"Because.""#),
                // on a file the slice changes, but about another slice or none: not this body's
                line("old1", "a.rs", "concern", "an old viewer worry", ""),
                line("old22", "a.rs", "fail", "queue for slice 7", r#","tags":["slice:7"]"#),
                line(
                    "near333",
                    "a.rs",
                    "concern",
                    "a near-miss tag",
                    r#","tags":["slice:s-old"]"#,
                ),
                // tagged for this slice, on a file it does not change: this body's
                line(
                    "mine4444",
                    "elsewhere.rs",
                    "blocker",
                    "needs a decision",
                    r#","tags":["slice:s"]"#,
                ),
            ]
            .join("\n"),
        );
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.body, "Because.\n\n- Blocker: needs a decision\n");
        assert_eq!(f.labels, ["cake", "qual:blocker"]);
        for_people(&f);
    }

    #[test]
    fn a_tagged_intent_wins_over_untagged_ones_on_the_slices_files() {
        let rs = parse(
            &[
                line("old1", "a.rs", "intent", "An old intent on the file", ""),
                line("new22", "b.rs", "intent", "This slice", r#","tags":["slice:s"]"#),
            ]
            .join("\n"),
        );
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "This slice");
        assert!(!f.body.contains("old intent"), "{}", f.body);
    }

    #[test]
    fn a_long_why_and_many_claims_stay_readable_in_a_minute() {
        let why = (1..=30)
            .map(|i| format!("Sentence {i} says why in seven words."))
            .collect::<Vec<_>>()
            .join(" ");
        let mut lines = vec![line(
            "int1",
            "a.rs",
            "intent",
            "Big",
            &format!(r#","detail":"{why}","tags":["slice:s"]"#),
        )];
        for i in 0..20 {
            lines.push(line(
                &format!("c{i:03}"),
                "a.rs",
                if i == 19 { "blocker" } else { "concern" },
                &format!("claim {i} holds for every input we tried"),
                r#","tags":["slice:s"]"#,
            ));
        }
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &parse(&lines.join("\n"))).unwrap();
        for_people(&f);
        // the why comes first and ends on a whole sentence
        assert!(f.body.starts_with("Sentence 1 says why"), "{}", f.body);
        assert!(f.body.split("\n\n").next().unwrap().ends_with('.'), "{}", f.body);
        // the blocker is not the one cut, and what was cut is counted
        assert!(f.body.contains("- Blocker: claim 19"), "{}", f.body);
        assert!(f.body.contains("more claims on this slice."), "{}", f.body);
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
        assert_eq!(
            f.body,
            "Land the setup.\n\ncycle goal: Isolated testing setup · week: cycle-2026-11-30 · owner: R\n\n[Hub goal page](https://hub/goal/g)\n"
        );
        for_people(&f);
        assert!(
            !f.body.contains("file://"),
            "local paths stay out of the PR"
        );
        assert!(render("u", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).is_none());
        assert_eq!(from_cycle_map(MAP, "").unwrap().len(), 2);
    }
}
