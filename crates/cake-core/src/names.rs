//! A qualifier names registry, `.qualifier-names.json` at the top of the repository (qualifier's
//! docs/selector-anchors.md, layer 2): the W3C Design Tokens shape, a capability a group and a
//! facet a token. Each token names one thing (`claxbot-pay.purchases-table`): `$description` is
//! its definition sentence ("the table that records …"), `$value` its selectors, and a place any
//! selector matches belongs to the name. [`resolve`] computes each name's places (file and lines)
//! at one commit; nothing stores them.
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

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::selector::{Lang, find_places};
use crate::tree::git;

/// Where the registry is, at the top of the repository.
pub const FILE: &str = ".qualifier-names.json";

/// One name's places at a commit, and why a selector found none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Places {
    /// The definition sentence (`$description`).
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

fn str_of(v: &serde_json::Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// The tokens of a registry: (dotted name, description, selectors). A group is an object whose
/// keys not starting with `$` are its members; a token is one with a `$value` list.
fn tokens(text: &str) -> Result<Vec<(String, String, Vec<Selector>)>> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("{FILE} is not JSON: {e}"))?;
    let mut out = vec![];
    fn walk(
        v: &serde_json::Value,
        name: &str,
        out: &mut Vec<(String, String, Vec<Selector>)>,
    ) {
        let Some(o) = v.as_object() else { return };
        if let Some(list) = o.get("$value").and_then(|x| x.as_array()) {
            let sels = list
                .iter()
                .map(|s| Selector {
                    kind: str_of(s, "type"),
                    path: str_of(s, "path"),
                    language: str_of(s, "language"),
                    grammar: str_of(s, "grammar"),
                    query: str_of(s, "query"),
                    exact: str_of(s, "exact"),
                    prefix: str_of(s, "prefix"),
                })
                .collect();
            out.push((name.to_string(), str_of(v, "$description"), sels));
            return;
        }
        for (k, child) in o.iter().filter(|(k, _)| !k.starts_with('$')) {
            let n = if name.is_empty() {
                k.clone()
            } else {
                format!("{name}.{k}")
            };
            walk(child, &n, out);
        }
    }
    walk(&v, "", &mut out);
    Ok(out)
}

/// Each name of `text` (a registry) resolved with `file`, which reads a path's text at the
/// commit the cut is made at (`None`: the file is not there).
pub fn resolve_with(text: &str, file: impl Fn(&str) -> Option<String>) -> Result<Names> {
    let mut out = Names::new();
    for (name, description, sels) in tokens(text)? {
        let mut p = Places {
            description,
            ..Places::default()
        };
        for s in &sels {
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
                    found.places = rs.into_iter().map(|(a, b)| (s.path.clone(), a, b)).collect();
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
    Ok(out)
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
            bad.push(format!("{n}: no such name in {FILE}"));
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

/// The registry at `commit` of `repo`, every name resolved there. No registry: no names.
pub fn resolve(repo: &Path, commit: &str) -> Result<Names> {
    let show = |path: &str| git(repo, &["show", &format!("{commit}:{path}")], &[], None).ok();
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
