//! A slice's PR fields, rendered from its qualifier intents, diff stat, and stack position.
//!
//! The first intent gives the title and quality citation. Each intent can contribute checks to the
//! body. A slice without an intent is held. The slice's other open annotations drive labels.
//! Superseded and resolved records are removed before rendering.
//!
//! The derivation tracks its inputs in [`Fields::inputs`] and its pinned records in [`Fields::pins`].

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::derive::{Facts, FileStat, Place};
use crate::diff::{Unit, lines};
use crate::tree::git;

/// Bump when the rendering changes, so every body renders anew.
pub const RENDERER: &str = "cake-pr/4";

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

/// Whether records are read from `path`: a directory's `.qual`, or one file's own `<file>.qual`.
pub(crate) fn may_hold_records(path: &str) -> bool {
    path.ends_with(".qual")
}

/// Whether `line` is an annotation [`parse`] reads, open or not.
fn is_annotation(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| {
        str_of(&v, "type") == "annotation"
            && !str_of(&v, "id").is_empty()
            && v.get("body").is_some_and(|b| !str_of(b, "kind").is_empty())
    })
}

/// The `<file>.qual` files `units` change in annotations alone. The name proves nothing (it may be
/// a data file), so one that is new under this name by a rename, is changed whole (a binary, a
/// mode), or has any other changed line is not among them.
pub(crate) fn record_files(units: &[Unit]) -> HashSet<String> {
    let (mut held, mut other) = (HashSet::new(), HashSet::new());
    for u in units {
        if !may_hold_records(&u.path) || u.path.rsplit('/').next() == Some(".qual") {
            continue;
        }
        let ls = lines(u);
        let records = !ls.is_empty()
            && ls.iter().all(|l| is_annotation(&l.text))
            && crate::tree::TextFile::of(u).old == u.path;
        let set = if records { &mut held } else { &mut other };
        set.insert(u.path.clone());
    }
    held.retain(|p| !other.contains(p));
    held
}

fn qual_files(repo: &Path, tree: &str) -> Result<Vec<String>> {
    // -z: git quotes a name with a special byte otherwise
    Ok(git(repo, &["ls-tree", "-r", "-z", "--name-only", tree], &[], None)?
        .split('\0')
        .filter(|n| may_hold_records(n))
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
/// short `title`) is the PR title. The record carries the goal step, week, owner and refs.
/// The record is tagged `slice:<id>` and has no file.
/// A slice the map leaves out gets no intent and is held.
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

/// What an intent claims about its change, read from the record alone, before any diff (Bobby,
/// 2026-12-18: cake derives from the qual before the implementation). The type is the record's
/// `change:<type>` tag; `change:breaking` is a flag beside it, not a type. `title:` and `target:`
/// are detail lines, like `check:`. The diff never fills any of them in: [`crate::change`] only
/// proves the diff against them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claim {
    /// the intent record's id
    pub intent: String,
    /// the intent's subject: a dotted name in the registry, or a path
    pub subject: String,
    /// the claimed type (`docs`, `test`, `refactor` ...), `None` when the intent claims none. Of
    /// two `change:` types the first is read.
    pub change: Option<String>,
    pub breaking: bool,
    pub title: Option<String>,
    pub target: Option<String>,
}

/// `intent`'s [`Claim`].
pub fn claim(intent: &Record) -> Claim {
    let detail = |key: &str| {
        intent
            .detail
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let changes: Vec<&str> = intent
        .tags
        .iter()
        .filter_map(|t| t.strip_prefix("change:"))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    Claim {
        intent: intent.id.clone(),
        subject: intent.subject.clone(),
        change: changes
            .iter()
            .find(|t| **t != "breaking")
            .map(|t| t.to_string()),
        breaking: changes.contains(&"breaking"),
        title: detail("title:"),
        target: detail("target:"),
    }
}

/// The claim of `slice`'s first intent (the one [`render`] titles the PR from), `None` when the
/// slice has no intent. `files` are the paths the slice changes, as [`for_slice`] takes them.
pub fn slice_claim(slice: &str, files: &[String], records: &[Record]) -> Option<Claim> {
    for_slice(slice, files, records).0.first().map(|r| claim(r))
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

/// Claim kinds that put a label on the PR while open, in label order.
const LABELLED: [&str; 3] = ["blocker", "fail", "concern"];

/// The named selectors a slice `selects`: each selector's file with its resolution (the lock's
/// record), and the slice's pressure rows ([`crate::pressure`]). They feed [`Fields::inputs`], so a
/// changed selector or a new pressure row renders anew; the body does not print them.
#[derive(Debug, Clone, Default)]
pub struct Selected {
    pub selectors: Vec<(crate::selector::Selector, crate::selector::Record)>,
    pub matches: Vec<crate::names::Match>,
    pub pressure: Vec<crate::pressure::Row>,
}

/// The stack position, linking branches whose open PR numbers are known.
pub fn stack_line(
    into: &str,
    above: Option<&str>,
    numbers: &dyn Fn(&str) -> Option<u64>,
) -> String {
    let link = |branch: &str| match numbers(branch) {
        Some(n) => format!("#{n}"),
        None => format!("`{branch}`"),
    };
    let into = link(into);
    match above {
        Some(branch) => format!("Stack: on {into}, under {}.", link(branch)),
        None => format!("Stack: on {into}."),
    }
}

/// The quality citation, changed paths, intent checks, and stack position, one entry per line.
fn body(
    slice: &str,
    first: &Record,
    intents: &[&Record],
    files: &[FileStat],
    place: &Place,
) -> String {
    let slug = first
        .tags
        .iter()
        .find_map(|tag| tag.strip_prefix("quality:"))
        .unwrap_or(slice);
    // the pin commit stays out of the text (it is in `Fields::pins`): amending the wip rewrites the
    // commit that wrote the record, and a body that named it would change what a signed order sends
    let id: String = first.id.chars().take(8).collect();
    let citation = format!("quality:{slug} · record {id}");

    let paths: Vec<&str> = files
        .iter()
        .filter(|f| !f.records)
        .map(|f| f.path.as_str())
        .filter(|path| *path != crate::names::FILE && path.rsplit('/').next() != Some(".qual"))
        .collect();
    let scope = match paths.as_slice() {
        [] => "Quality records and selectors only.".to_string(),
        [a] => format!("Touches `{a}`."),
        [a, b] => format!("Touches `{a}` and `{b}`."),
        [a, b, c] => format!("Touches `{a}`, `{b}` and `{c}`."),
        [a, b, c, rest @ ..] => format!("Touches `{a}`, `{b}`, `{c}` and {} more.", rest.len()),
    };

    let mut lines = vec![citation, scope];
    let mut checks = intents
        .iter()
        .flat_map(|&intent| {
            intent
                .detail
                .lines()
                .filter_map(|line| line.strip_prefix("check: "))
                .map(move |check| format!("- {}: {check}", intent.subject))
        })
        .peekable();
    if checks.peek().is_some() {
        lines.push("Claims:".to_string());
        lines.extend(checks);
    }

    lines.push(stack_line(&place.into, place.above.as_deref(), &|_| None));
    lines.join("\n") + "\n"
}

/// The PR fields of `slice`, or `None` when it has no intent record (it is held).
/// The first intent's summary supplies the title. The body cites that intent and includes the
/// changed paths, intent checks, and stack position. Open claim records supply the labels.
/// The records, `take` selectors, named selections, diff facts, and place feed [`Fields::inputs`].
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
    if !sel.matches.is_empty() {
        inputs["matches"] = serde_json::json!(sel.matches);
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
        body: body(slice, first, &intents, &f.files, place),
        labels,
        inputs,
        pins: pins(&used),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn stack_position_links_only_known_pull_requests() {
        use super::stack_line;

        let numbers = |head: &str| match head {
            "lower" => Some(266),
            "upper" => Some(268),
            _ => None,
        };
        assert_eq!(stack_line("main", None, &numbers), "Stack: on `main`.");
        assert_eq!(
            stack_line("main", Some("upper"), &numbers),
            "Stack: on `main`, under #268."
        );
        assert_eq!(
            stack_line("lower", Some("upper"), &numbers),
            "Stack: on #266, under #268."
        );
        assert_eq!(
            stack_line("lower", Some("unknown"), &numbers),
            "Stack: on #266, under `unknown`."
        );
        assert_eq!(stack_line("lower", None, &numbers), "Stack: on #266.");
    }

    use super::*;
    use crate::derive::Test;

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
                    // `b.qual` stands for a data file, `z.rs.qual` for one file's records
                    records: *p == "z.rs.qual",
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
    fn the_body_omits_proof_records_but_a_failure_still_labels_the_pr() {
        let tag = r#","tags":["slice:s"]"#;
        let rs = parse(
            &[
                line(
                    "int111",
                    "a.rs",
                    "intent",
                    "Parse faster",
                    r#","detail":"Large files open at once.""#,
                ),
                line("p1", "a.rs", "pass", "cargo test parse_fast ok", tag),
                line("f1", "a.rs", "fail", "tests/parse.rs red in CI", tag),
            ]
            .join("\n"),
        );
        let f = render("s", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).unwrap();
        assert_eq!(f.title, "Parse faster");
        assert_eq!(
            f.body,
            "quality:s · record int111\nTouches `a.rs`.\nStack: on `main`.\n"
        );
        assert_eq!(f.labels, ["cake", "qual:fail"]);
    }

    #[test]
    fn an_intent_supplies_the_title_and_a_concern_supplies_a_label() {
        let records = parse(
            &[
                line(
                    "int1",
                    "a.rs:1",
                    "intent",
                    "Parse faster",
                    r#","detail":"Bobby asked.","tags":["slice:s"]"#,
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
        let f = render(
            "s",
            &["a.rs".into()],
            &none(),
            &facts(&["a.rs"]),
            &place(),
            &records,
        )
        .unwrap();
        assert_eq!(f.title, "Parse faster");
        assert_eq!(
            f.body,
            "quality:s · record int1\nTouches `a.rs`.\nStack: on `main`.\n"
        );
        assert_eq!(f.labels, ["cake", "qual:concern"]);
    }

    #[test]
    fn take_money_body_cites_the_pinned_intent() {
        let mut records = parse(
            r#"{"metabox":"1","type":"annotation","subject":"pay","issuer":"mailto:bobby@localhost","issuer_type":"human","created_at":"2026-12-15T23:21:28.027076Z","id":"ed85fd11e985d1954f89c7c76c148d74a389ebd7f29cdb59f91e9c16b85c7209","body":{"detail":"name: .qualifier-names.json#pay","kind":"intent","summary":"A user can pay with Stripe and get credits they can spend","supersedes":"116a2a68049053259ac1292101118dd755c7525bcbc785b575b7fb784531d15a","tags":["quality:take-money","goal:cycle-2026-11-30-claxbot-ability-to-pay","session:claude-code:6cc500a8-34f6-416a-a99f-49d39c7e6f4d"]}}"#,
        );
        records[0].at = Some("cbab5281f828b7c89978bc1de0098fb4e9096af9".into());
        let f = render(
            "take-money",
            &[],
            &none(),
            &facts(&[".qual", ".qualifier-names.json"]),
            &Place {
                n: 1,
                m: 5,
                into: "main".into(),
                above: Some("quality/stripe-only".into()),
            },
            &records,
        )
        .unwrap();
        assert_eq!(f.title, records[0].summary);
        assert_eq!(
            f.body,
            "quality:take-money · record ed85fd11\n\
             Quality records and selectors only.\n\
             Stack: on `main`, under `quality/stripe-only`.\n"
        );
        let signed = crate::derive::sign(f.body);
        assert!(signed.lines().filter(|line| !line.is_empty()).count() <= 5);
        assert_eq!(signed.lines().last(), Some(crate::derive::MARKER));
    }

    #[test]
    fn the_stripe_staging_claim_comes_from_the_intents_check() {
        let records = parse(
            r#"{"metabox":"1","type":"annotation","subject":"pay.stripe-staging","issuer":"mailto:bobby@localhost","issuer_type":"human","created_at":"2026-12-15T23:29:07.783030Z","id":"26b407df17320f70aff7d917ec595ca2d8ef1e6f63b23456228dd7f50a173696","body":{"detail":"name: .qualifier-names.json#pay.stripe-staging\ncheck: node --test crates/clax-worker/deploy-lib.test.mjs","kind":"intent","references":"ff22ba7e4c1aa2e51188d64f2feead7fd28829506a39c1aec967a0d33d54ec4b","summary":"Staging sells test credits only when its environment holds a Stripe test key and a webhook signing secret; a live key or a malformed secret is refused, and production never takes them","tags":["quality:stripe-only","goal:cycle-2026-11-30-claxbot-ability-to-pay","session:claude-code:6cc500a8-34f6-416a-a99f-49d39c7e6f4d"]}}"#,
        );
        let f = render(
            "stripe-only",
            &[],
            &none(),
            &facts(&["crates/clax-worker/deploy-lib.mjs"]),
            &place(),
            &records,
        )
        .unwrap();
        assert_eq!(
            f.body,
            "quality:stripe-only · record 26b407df\n\
             Touches `crates/clax-worker/deploy-lib.mjs`.\n\
             Claims:\n\
             - pay.stripe-staging: node --test crates/clax-worker/deploy-lib.test.mjs\n\
             Stack: on `main`.\n"
        );
    }

    #[test]
    fn the_body_keeps_non_quality_paths_and_intent_checks_in_order() {
        let records = parse(
            &[
                line(
                    "first1",
                    "selector.one",
                    "intent",
                    "First",
                    r#","detail":"name: selector.one\ncheck: first\ncheck: second","tags":["slice:s","quality:goal"]"#,
                ),
                line(
                    "second2",
                    "selector.two",
                    "intent",
                    "Second",
                    r#","detail":"check: third","tags":["slice:s"]"#,
                ),
            ]
            .join("\n"),
        );
        let f = render(
            "s",
            &[],
            &none(),
            &facts(&[
                "z.rs",
                "z.rs.qual",
                "nested/.qual",
                "a.rs",
                ".qualifier-names.json",
                "b.qual",
                "c.rs",
            ]),
            &place(),
            &records,
        )
        .unwrap();
        assert_eq!(f.title, "First");
        assert_eq!(
            f.body,
            "quality:goal · record first1\n\
             Touches `z.rs`, `a.rs`, `b.qual` and 1 more.\n\
             Claims:\n\
             - selector.one: first\n\
             - selector.one: second\n\
             - selector.two: third\n\
             Stack: on `main`.\n"
        );
    }

    #[test]
    fn only_records_tagged_for_the_slice_are_its_claims() {
        let rs = parse(
            &[
                line("int1", "a.rs", "intent", "Do it", r#","detail":"Because.""#),
                // These claims are about another slice or have no slice tag.
                line("old1", "a.rs", "concern", "an old viewer worry", ""),
                line("old22", "a.rs", "fail", "queue for slice 7", r#","tags":["slice:7"]"#),
                line(
                    "near333",
                    "a.rs",
                    "concern",
                    "a near-miss tag",
                    r#","tags":["slice:s-old"]"#,
                ),
                // The tagged blocker labels this slice even on a different file.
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
        assert_eq!(
            f.body,
            "quality:s · record int1\nTouches `a.rs`.\nStack: on `main`.\n"
        );
        assert_eq!(f.labels, ["cake", "qual:blocker"]);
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
        assert!(
            f.body.starts_with("quality:s · record new22\n"),
            "{}",
            f.body
        );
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
            "quality:s · record goal:g#s\nTouches `a.rs`.\nStack: on `main`.\n"
        );
        assert!(
            !f.body.contains("file://"),
            "local paths stay out of the PR"
        );
        assert!(render("u", &["a.rs".into()], &none(), &facts(&["a.rs"]), &place(), &rs).is_none());
        assert_eq!(from_cycle_map(MAP, "").unwrap().len(), 2);
    }

    #[test]
    fn the_change_claim_title_and_target_come_from_the_intent_alone() {
        let rs = parse(
            &[
                line(
                    "int1",
                    "pay.docs",
                    "intent",
                    "Say how pay refunds",
                    r#","detail":"title: document refunds\ntarget: pay.refund\ncheck: none","tags":["slice:s","change:docs","change:breaking"]"#,
                ),
                line("int22", "b.rs", "intent", "Another", r#","tags":["slice:t"]"#),
            ]
            .join("\n"),
        );
        let c = slice_claim("s", &["docs/pay.md".into()], &rs).unwrap();
        assert_eq!(
            c,
            Claim {
                intent: "int1".into(),
                subject: "pay.docs".into(),
                change: Some("docs".into()),
                breaking: true,
                title: Some("document refunds".into()),
                target: Some("pay.refund".into()),
            }
        );
        // no change: tag is no claim; the diff never fills one in
        let t = slice_claim("t", &["b.rs".into()], &rs).unwrap();
        assert_eq!((t.change, t.breaking, t.title, t.target), (None, false, None, None));
        // breaking alone is a flag, not a type
        let b = parse(&line("int1", "a.rs", "intent", "x", r#","tags":["slice:s","change:breaking"]"#));
        assert_eq!(slice_claim("s", &[], &b).unwrap().change, None);
        assert!(slice_claim("u", &[], &rs).is_none(), "a slice with no intent has no claim");
    }
}
