//! Cake's per-target qualifier names registry, with the repository's W3C Design Tokens file as
//! a fallback. A token names one thing (`claxbot-pay.purchases-table`). Its description defines
//! it and its value lists its selectors. Dotted names express groups. Resolution computes each
//! token's places (file and lines) at one commit.
//!
//! The selectors read: `file` (`path`: the whole file), `quote` (`path`, `exact`, and a `prefix`
//! that only makes the match unique: every place `exact` occurs after `prefix`, its own lines)
//! and `tree-sitter` (`language`, `grammar`, `path`, `query`: the nodes captured as `@target`,
//! out to an enclosing `export_statement` and up over the comments, attributes and decorators
//! directly above). A tree-sitter selector whose `grammar` is not the one compiled in, or whose
//! file does not parse cleanly, finds nothing and says so. A
//! `refined_by` query only narrows places inside its selector's (a SQL statement inside a Rust
//! string): no hunk meets the refined place without meeting the outer one, so the outer place is
//! what a cut reads and `refined_by` is not run.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::selector::{Lang, find_places};
use crate::tree::git;

/// The legacy registry path and the file part of a qual's name reference.
pub const FILE: &str = ".qualifier-names.json";

/// One name's places at a commit, and why a selector found none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Places {
    /// The definition sentence.
    pub description: String,
    /// (file, first line, last line), 1-based inclusive, in selector order.
    pub places: Vec<(String, usize, usize)>,
    /// Per selector that found nothing: why.
    pub notes: Vec<String>,
    /// Each selector's own places, in registry order: what [`check`] compares.
    pub selectors: Vec<Found>,
}

/// One selector of a name, at a commit: its kind, path and places (file, first, last line).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Found {
    pub kind: String,
    pub path: String,
    pub places: Vec<(String, usize, usize)>,
    /// Why it found nothing, when it found nothing.
    pub why: Option<String>,
}

/// Every name in the registry, by its dotted path, with its places.
pub type Names = BTreeMap<String, Places>;

/// One selector, as the registry writes it.
#[derive(Debug, Clone)]
struct Selector {
    kind: String,
    path: String,
    language: String,
    grammar: String,
    query: String,
    exact: String,
    prefix: String,
}

fn str_of(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retired: bool,
}

/// Read the groups and tokens of a legacy registry, each parent before its children.
fn tokens(text: &str) -> Result<Vec<Entry>> {
    fn walk(v: &Value, name: &str, out: &mut Vec<Entry>) {
        let Some(object) = v.as_object() else { return };
        let value = object.get("$value").and_then(Value::as_array);
        if !name.is_empty() || value.is_some() {
            out.push(Entry {
                name: name.to_string(),
                description: str_of(v, "$description"),
                kind: value
                    .and_then(|_| v.get("$type"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                value: value.cloned(),
                supersedes: None,
                retired: false,
            });
        }
        if value.is_some() {
            return;
        }
        for (key, child) in object.iter().filter(|(key, _)| !key.starts_with('$')) {
            let child_name = if name.is_empty() {
                key.clone()
            } else {
                format!("{name}.{key}")
            };
            walk(child, &child_name, out);
        }
    }

    let value = serde_json::from_str(text).with_context(|| format!("{FILE} is not JSON"))?;
    let mut entries = Vec::new();
    walk(&value, "", &mut entries);
    Ok(entries)
}

/// Convert a legacy registry to one JSON object per group or token, parent first.
pub fn to_jsonl(json_text: &str) -> Result<String> {
    let mut out = String::new();
    for entry in tokens(json_text)? {
        out.push_str(&serde_json::to_string(&entry)?);
        out.push('\n');
    }
    Ok(out)
}

fn jsonl_entries(text: &str) -> Result<BTreeMap<String, Entry>> {
    let mut entries = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        ensure!(
            line.trim_start().starts_with('{'),
            "line {number}: expected a JSON object"
        );
        let entry: Entry = serde_json::from_str(line).with_context(|| format!("line {number}"))?;
        ensure!(
            !entry.name.split('.').any(str::is_empty),
            "line {number}: invalid dotted name {:?}",
            entry.name
        );
        ensure!(
            entry.kind.is_none() || entry.value.is_some(),
            "line {number}: a group has no type"
        );
        if entry.retired {
            ensure!(
                entry.supersedes.is_some() && entry.value.as_ref().is_some_and(Vec::is_empty),
                "line {number}: retirement requires supersedes and an empty value"
            );
        }
        if let Some(previous) = &entry.supersedes {
            ensure!(
                entries.remove(previous).is_some(),
                "line {number}: supersedes refers to an unknown name {previous:?}"
            );
        } else if seen.contains(&entry.name) {
            bail!(
                "line {number}: duplicate name {:?} requires supersedes",
                entry.name
            );
        }
        seen.insert(entry.name.clone());
        entries.insert(entry.name.clone(), entry);
    }
    Ok(entries)
}

/// Each token of a legacy registry resolved with `file`, which reads a path's text at the
/// commit the cut is made at (`None`: the file is not there).
pub fn resolve_with(text: &str, file: impl Fn(&str) -> Option<String>) -> Result<Names> {
    Ok(resolve_entries(tokens(text)?, file))
}

fn resolve_entries(
    entries: impl IntoIterator<Item = Entry>,
    file: impl Fn(&str) -> Option<String>,
) -> Names {
    let mut out = Names::new();
    for Entry {
        name,
        description,
        value,
        retired,
        ..
    } in entries
    {
        let Some(selectors) = value.filter(|_| !retired) else {
            continue;
        };
        let mut p = Places {
            description,
            ..Places::default()
        };
        for selector in &selectors {
            let s = Selector {
                kind: str_of(selector, "type"),
                path: str_of(selector, "path"),
                language: str_of(selector, "language"),
                grammar: str_of(selector, "grammar"),
                query: str_of(selector, "query"),
                exact: str_of(selector, "exact"),
                prefix: str_of(selector, "prefix"),
            };
            let mut found = Found {
                kind: s.kind.clone(),
                path: s.path.clone(),
                ..Found::default()
            };
            let Some(src) = file(&s.path) else {
                p.notes.push(format!("{}: no such file", s.path));
                found.why = Some("no such file".into());
                p.selectors.push(found);
                continue;
            };
            let got: Result<Vec<(usize, usize)>> = match s.kind.as_str() {
                "file" => Ok(vec![(1, src.lines().count().max(1))]),
                // the prefix only makes the match unique: the place is the lines `exact` spans
                "quote" if !s.exact.is_empty() => Ok(src
                    .match_indices(&format!("{}{}", s.prefix, s.exact))
                    .map(|(i, _)| {
                        let a = src[..i + s.prefix.len()].matches('\n').count() + 1;
                        (a, a + s.exact.matches('\n').count())
                    })
                    .collect()),
                "tree-sitter" => match Lang::parse(&s.language) {
                    None => Err(anyhow!("no {} grammar is compiled in", s.language)),
                    Some(l) if l.grammar_at() != s.grammar => Err(anyhow!(
                        "the selector is for {}, the grammar compiled in is {}",
                        s.grammar,
                        l.grammar_at()
                    )),
                    Some(l) => find_places(l, &s.query, "target", &src),
                },
                k => Err(anyhow!("a `{k}` selector is not read yet")),
            };
            match got {
                Ok(rs) if rs.is_empty() => {
                    p.notes.push(format!("{}: 0 matches", s.path));
                    found.why = Some("0 matches".into());
                }
                Ok(rs) => {
                    found.places = rs
                        .into_iter()
                        .map(|(a, b)| (s.path.clone(), a, b))
                        .collect();
                    p.places.extend(found.places.iter().cloned());
                }
                Err(e) => {
                    p.notes.push(format!("{}: {e:#}", s.path));
                    found.why = Some(format!("{e:#}"));
                }
            }
            p.selectors.push(found);
        }
        out.insert(name, p);
    }
    out
}

/// Refuses, naming each selector, file and lines, what a cut cannot be made from: a selector of
/// one of `cited` that finds nothing, and two selectors (of one name, of two, or of two qualities)
/// whose places overlap, whether or not any change falls in the overlap. A name of `cited` the
/// registry does not hold is refused too. Pure: the cut derivation calls it before cutting, and
/// fails when it does.
pub fn check(names: &Names, cited: &[&str]) -> Result<()> {
    let mut bad: Vec<String> = vec![];
    // (name, selector index, kind, file, first, last)
    let mut all: Vec<(&str, usize, &str, &str, usize, usize)> = vec![];
    let mut seen: Vec<&str> = vec![];
    for n in cited {
        if seen.contains(n) {
            continue;
        }
        seen.push(n);
        let Some(p) = names.get(*n) else {
            bad.push(format!("{n}: no such name in the registry"));
            continue;
        };
        if p.selectors.is_empty() {
            bad.push(format!("{n}: has no selector"));
        }
        for (i, s) in p.selectors.iter().enumerate() {
            if s.places.is_empty() {
                bad.push(format!(
                    "{n} selector {i} ({}) on {}: resolves to nothing ({})",
                    s.kind,
                    s.path,
                    s.why.as_deref().unwrap_or("0 matches")
                ));
            }
            for (f, a, b) in &s.places {
                all.push((*n, i, s.kind.as_str(), f.as_str(), *a, *b));
            }
        }
    }
    for (k, x) in all.iter().enumerate() {
        for y in &all[k + 1..] {
            if x.3 == y.3 && x.4 <= y.5 && y.4 <= x.5 {
                bad.push(format!(
                    "{} selector {} ({}) {}:{}-{} overlaps {} selector {} ({}) {}:{}-{}",
                    x.0, x.1, x.2, x.3, x.4, x.5, y.0, y.1, y.2, y.3, y.4, y.5
                ));
            }
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "the selectors cannot cut, nothing derived:\n  {}",
            bad.join("\n  ")
        ))
    }
}

/// Resolve the repository's legacy registry at `commit`. No registry means no names.
pub fn resolve(repo: &Path, commit: &str) -> Result<Names> {
    resolve_at(None, repo, commit)
}

/// Resolve the target's Cake-side registry against the files at `commit`.
/// An absent target or file uses the legacy registry at that commit.
pub fn resolve_for(target: Option<&str>, repo: &Path, commit: &str) -> Result<Names> {
    let Some(target) = target else {
        return resolve(repo, commit);
    };
    let slug = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    };
    let (owner, name) = target
        .split_once('/')
        .context("registry target must be owner/repo")?;
    ensure!(
        slug(owner) && slug(name),
        "invalid registry target {target:?}"
    );

    let root = std::env::var_os("CAKE_NAMES_DIR")
        .map(PathBuf::from)
        .or_else(|| gix::path::env::home_dir().map(|home| home.join(".local/state/cake/names")));
    let path = root.map(|dir| dir.join(owner).join(format!("{name}.jsonl")));
    resolve_at(path.as_deref(), repo, commit)
}

fn resolve_at(path: Option<&Path>, repo: &Path, commit: &str) -> Result<Names> {
    let show = |path: &str| git(repo, &["show", &format!("{commit}:{path}")], &[], None).ok();
    if let Some(path) = path {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let entries =
                    jsonl_entries(&text).with_context(|| format!("{}", path.display()))?;
                return Ok(resolve_entries(entries.into_values(), show));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        }
    }
    match show(FILE) {
        None => Ok(Names::new()),
        Some(text) => resolve_with(&text, show),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REG: &str = r#"{
      "pay": {
        "$description": "taking payment",
        "orders-table": {"$type": "table", "$description": "the table of orders",
          "$value": [{"type": "tree-sitter", "language": "rust", "grammar": "tree-sitter-rust@0.24.2",
            "path": "src/m.rs", "query": "(function_item name: (identifier) @n (#eq? @n \"orders\")) @target"}]},
        "banner": {"$description": "the banner text",
          "$value": [{"type": "quote", "path": "web/x.txt", "exact": "Buy credits"}]},
        "old": {"$description": "a grammar that moved",
          "$value": [{"type": "tree-sitter", "language": "rust", "grammar": "tree-sitter-rust@0.20.0",
            "path": "src/m.rs", "query": "(function_item) @target"}]}
      }
    }"#;

    #[test]
    fn clax_registry_round_trips_with_each_parent_first() {
        let source = include_str!("../tests/fixtures/clax-qualifier-names.json");
        let converted = to_jsonl(source).unwrap();
        let expected = tokens(source).unwrap();
        let mut seen = BTreeSet::new();
        assert_eq!(converted.lines().count(), expected.len());
        for (line, entry) in converted.lines().zip(&expected) {
            let object: Value = serde_json::from_str(line).unwrap();
            assert!(object.is_object());
            assert_eq!(object["name"], entry.name.as_str());
            if let Some((parent, _)) = entry.name.rsplit_once('.') {
                assert!(seen.contains(parent), "missing earlier parent {parent}");
            }
            assert!(seen.insert(entry.name.as_str()));
        }
        let round_trip = jsonl_entries(&converted).unwrap();
        assert_eq!(round_trip.len(), expected.len());
        for entry in expected {
            assert_eq!(round_trip.get(&entry.name), Some(&entry));
        }
    }

    #[test]
    fn converter_lists_each_parent_before_its_children_and_siblings_by_name() {
        // serde_json's map is sorted (no preserve_order: that would reorder every JSON object
        // the workspace hashes), so the output is the same for any key order in the source
        let converted = to_jsonl(r#"{"z":{"b":{},"a":{}},"a":{}}"#).unwrap();
        let names: Vec<String> = converted
            .lines()
            .map(|line| serde_json::from_str::<Entry>(line).unwrap().name)
            .collect();
        assert_eq!(names, ["a", "z", "z.a", "z.b"]);
    }

    #[test]
    fn superseding_a_name_replaces_its_value_and_can_retire_it() {
        let original = r#"{"name":"pay.orders","value":[{"type":"file","path":"old.rs"}]}"#;
        let replacement = r#"{"name":"pay.orders","supersedes":"pay.orders","value":[{"type":"file","path":"new.rs"}]}"#;
        let retired =
            r#"{"name":"pay.orders","supersedes":"pay.orders","value":[],"retired":true}"#;
        let text = format!("{original}\n{replacement}");
        let entries = jsonl_entries(&text).unwrap();
        let names = resolve_entries(entries.into_values(), |_| Some("code".into()));
        assert_eq!(names["pay.orders"].places, [("new.rs".to_string(), 1, 1)]);

        let entries = jsonl_entries(&format!("{text}\n{retired}")).unwrap();
        assert!(resolve_entries(entries.into_values(), |_| None).is_empty());
    }

    #[test]
    fn repeating_a_name_without_supersedes_reports_its_line() {
        let entry = r#"{"name":"pay","description":"Taking payment"}"#;
        let error = jsonl_entries(&format!("{entry}\n{entry}")).unwrap_err();
        assert!(error.to_string().contains("line 2: duplicate name \"pay\""));
    }

    fn file(p: &str) -> Option<String> {
        match p {
            "src/m.rs" => Some("fn a() {}\n\nfn orders() {\n    1\n}\n".into()),
            "web/x.txt" => Some("hello\nBuy credits now\n".into()),
            _ => None,
        }
    }

    #[test]
    fn each_name_resolves_to_the_places_its_selectors_match() {
        let n = resolve_with(REG, file).unwrap();
        assert_eq!(
            n.keys().collect::<Vec<_>>(),
            ["pay.banner", "pay.old", "pay.orders-table"]
        );
        assert_eq!(n["pay.orders-table"].places, [("src/m.rs".to_string(), 3, 5)]);
        assert_eq!(n["pay.orders-table"].description, "the table of orders");
        assert_eq!(n["pay.banner"].places, [("web/x.txt".to_string(), 2, 2)]);
    }

    fn quotes(sels: &[(&str, &str)]) -> Names {
        let v: Vec<serde_json::Value> = sels
            .iter()
            .map(|(p, e)| serde_json::json!({"type": "quote", "path": p, "exact": e}))
            .collect();
        let reg = serde_json::json!({"g": {"one": {"$value": [v[0]]}, "two": {"$value": v[1..]}}});
        resolve_with(&reg.to_string(), |p| {
            (p == "f.txt").then(|| "a\nb\nc\nd\ne\n".to_string())
        })
        .unwrap()
    }

    #[test]
    fn selectors_that_each_find_a_place_and_overlap_none_pass_the_check() {
        let n = quotes(&[("f.txt", "a\nb"), ("f.txt", "d"), ("f.txt", "e")]);
        check(&n, &["g.one", "g.two"]).unwrap();
    }

    #[test]
    fn a_selector_that_finds_nothing_is_refused_naming_it_and_its_file() {
        let n = quotes(&[("f.txt", "a"), ("f.txt", "zzz"), ("gone.txt", "a")]);
        let e = check(&n, &["g.one", "g.two", "g.nope"]).unwrap_err().to_string();
        assert!(e.contains("g.two selector 0 (quote) on f.txt: resolves to nothing (0 matches)"), "{e}");
        assert!(e.contains("g.two selector 1 (quote) on gone.txt: resolves to nothing (no such file)"), "{e}");
        assert!(e.contains("g.nope: no such name"), "{e}");
        assert!(!e.contains("g.one"), "{e}");
    }

    #[test]
    fn overlapping_selectors_are_refused_even_where_nothing_changed() {
        // across names: g.one's a-b and g.two's b; within a name: g.two's b and b-c
        let n = quotes(&[("f.txt", "a\nb"), ("f.txt", "b"), ("f.txt", "b\nc")]);
        let e = check(&n, &["g.one", "g.two"]).unwrap_err().to_string();
        assert!(e.contains("g.one selector 0 (quote) f.txt:1-2 overlaps g.two selector 0 (quote) f.txt:2-2"), "{e}");
        assert!(e.contains("g.two selector 0 (quote) f.txt:2-2 overlaps g.two selector 1 (quote) f.txt:2-3"), "{e}");
    }

    fn one(sel: serde_json::Value, path: &str, text: &str) -> Places {
        let reg = serde_json::json!({"g": {"n": {"$value": [sel]}}});
        let (path, text) = (path.to_string(), text.to_string());
        resolve_with(&reg.to_string(), move |p| (p == path).then(|| text.clone()))
            .unwrap()
            .remove("g.n")
            .unwrap()
    }

    #[test]
    fn a_file_selector_takes_the_whole_file() {
        let p = one(serde_json::json!({"type": "file", "path": "a.rs"}), "a.rs", "x\ny\nz\n");
        assert_eq!(p.places, [("a.rs".to_string(), 1, 3)]);
    }

    #[test]
    fn a_quote_prefix_only_makes_the_match_unique_and_is_not_the_place() {
        let sel = serde_json::json!({"type": "quote", "path": "a.txt", "prefix": "pay:\n", "exact": "go"});
        let p = one(sel, "a.txt", "go\nhome:\ngo\npay:\ngo\n");
        assert_eq!(p.places, [("a.txt".to_string(), 5, 5)]);
    }

    #[test]
    fn a_tree_sitter_place_takes_the_comments_and_attributes_directly_above() {
        let src = "fn a() {}\n\n// not this: a blank line follows\n\n/// orders\n#[inline]\n// and this\nfn orders() {\n    1\n}\n";
        let sel = serde_json::json!({"type": "tree-sitter", "language": "rust", "grammar": "tree-sitter-rust@0.24.2",
            "path": "m.rs", "query": "(function_item name: (identifier) @n (#eq? @n \"orders\")) @target"});
        assert_eq!(one(sel, "m.rs", src).places, [("m.rs".to_string(), 5, 10)]);
    }

    #[test]
    fn a_tree_sitter_place_widens_to_its_export_statement() {
        let src = "const a = 1;\n/** orders */\nexport function orders(): number {\n  return 1;\n}\n";
        let sel = serde_json::json!({"type": "tree-sitter", "language": "typescript", "grammar": "tree-sitter-typescript@0.23.2",
            "path": "m.ts", "query": "(function_declaration name: (identifier) @n (#eq? @n \"orders\")) @target"});
        assert_eq!(one(sel, "m.ts", src).places, [("m.ts".to_string(), 2, 5)]);
    }

    #[test]
    fn a_file_that_does_not_parse_cleanly_has_no_places_and_says_so() {
        let sel = serde_json::json!({"type": "tree-sitter", "language": "rust", "grammar": "tree-sitter-rust@0.24.2",
            "path": "m.rs", "query": "(function_item) @target"});
        let p = one(sel, "m.rs", "fn orders() {\n");
        assert!(p.places.is_empty());
        assert!(p.notes[0].contains("does not parse cleanly"), "{:?}", p.notes);
    }

    #[test]
    fn a_selector_for_another_grammar_finds_nothing_and_says_why() {
        let n = resolve_with(REG, file).unwrap();
        assert!(n["pay.old"].places.is_empty());
        assert!(
            n["pay.old"].notes[0].contains("tree-sitter-rust@0.20.0"),
            "{:?}",
            n["pay.old"].notes
        );
    }
}
