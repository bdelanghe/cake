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
//! file does not parse cleanly, finds nothing and says so. Pathless Rust and SQL `kind` selectors
//! pin matches in the derived plan. A `refined_by` query only narrows places inside its
//! selector's (a SQL statement inside a Rust
//! string): no hunk meets the refined place without meeting the outer one, so the outer place is
//! what a cut reads and `refined_by` is not run.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::selector::{KindSelector, Lang, RustSource, SqlFile, find_places};
use crate::tree::{git, git_bytes};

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

/// One selector of a name at a commit, with its legacy places or pathless matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Found {
    pub kind: String,
    pub path: String,
    pub places: Vec<(String, usize, usize)>,
    /// The pathless matches pinned by freeze.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<Match>,
    #[serde(skip)]
    pathless: bool,
    /// Why it found nothing, when it found nothing.
    pub why: Option<String>,
}

/// A syntax node resolved at the commit being frozen. Lines are 1-based and inclusive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Match {
    pub name: String,
    pub selector_index: usize,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub blob_sha: String,
    pub node_sha256: String,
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
        for (index, selector) in entry.value.iter().flatten().enumerate() {
            if selector.get("kind").is_some() {
                for key in ["path", "line", "span", "sha", "exact", "prefix", "query"] {
                    ensure!(
                        selector.get(key).is_none(),
                        "line {number}: selector {index} with kind forbids key {key:?}"
                    );
                }
                KindSelector::read(selector)
                    .map_err(|e| anyhow!("line {number}: {} selector {index}: {e}", entry.name))?;
            }
        }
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
    Ok(resolve_entries(tokens(text)?, file, None))
}

fn resolve_entries(
    entries: impl IntoIterator<Item = Entry>,
    file: impl Fn(&str) -> Option<String>,
    tree: Option<&SourceTree<'_>>,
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
        for (index, selector) in selectors.iter().enumerate() {
            if selector.get("kind").is_some() {
                let found = resolve_kind(tree, &name, index, selector);
                if let Some(why) = &found.why {
                    p.notes.push(format!("selector {index}: {why}"));
                }
                p.selectors.push(found);
                continue;
            }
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

struct SourceFile<'a> {
    path: &'a str,
    blob: &'a str,
    source: OnceCell<Result<Source>>,
}

enum Source {
    Rust(RustSource),
    Sql(SqlFile),
}

struct SourceTree<'a> {
    repo: &'a Path,
    files: Vec<SourceFile<'a>>,
    packages: BTreeMap<&'a str, String>,
}

impl<'a> SourceTree<'a> {
    fn read(repo: &'a Path, listing: &'a str) -> Result<Self> {
        let mut files = vec![];
        let mut packages = BTreeMap::new();
        for entry in listing.split_terminator('\0') {
            let Some((head, path)) = entry.split_once('\t') else {
                bail!("invalid git ls-tree entry");
            };
            let mut fields = head.split_whitespace();
            let mode = fields.next();
            if fields.next() != Some("blob") || mode == Some("120000") {
                continue;
            }
            let blob = fields.next().context("missing blob id")?;
            if path.ends_with(".rs") || path.ends_with(".sql") {
                files.push(SourceFile {
                    path,
                    blob,
                    source: OnceCell::new(),
                });
            } else if Path::new(path)
                .file_name()
                .is_some_and(|name| name == "Cargo.toml")
            {
                let text = git(repo, &["cat-file", "blob", blob], &[], None)?;
                let manifest: toml::Table = toml::from_str(&text)
                    .with_context(|| format!("read {path} at the frozen commit"))?;
                if let Some(name) = manifest
                    .get("package")
                    .and_then(|package| package.get("name"))
                    .and_then(toml::Value::as_str)
                {
                    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
                    packages.insert(dir, name.to_owned());
                }
            }
        }
        files.sort_by_key(|file| file.path);
        Ok(Self {
            repo,
            files,
            packages,
        })
    }

    fn position<'p>(&'p self, path: &'p str) -> (Option<&'p str>, Vec<&'p str>) {
        let file = Path::new(path);
        let package = file.ancestors().skip(1).find_map(|dir| {
            let dir = dir.to_str()?;
            self.packages.get(dir).map(|name| (dir, name.as_str()))
        });
        let under_src = match package {
            Some((dir, _)) => file.strip_prefix(Path::new(dir).join("src")).ok(),
            None => path
                .strip_prefix("src/")
                .or_else(|| path.split_once("/src/").map(|(_, tail)| tail))
                .map(Path::new),
        };
        let mut modules = vec![];
        if let Some(relative) = under_src.and_then(Path::to_str) {
            if !matches!(relative, "lib.rs" | "main.rs") {
                let path = relative
                    .strip_suffix("/mod.rs")
                    .or_else(|| relative.strip_suffix(".rs"));
                modules.extend(path.into_iter().flat_map(|p| p.split('/')));
            }
        }
        (package.map(|(_, name)| name), modules)
    }
}

fn resolve_kind(
    tree: Option<&SourceTree<'_>>,
    name: &str,
    selector_index: usize,
    value: &Value,
) -> Found {
    let mut found = Found {
        kind: str_of(value, "kind"),
        pathless: true,
        ..Found::default()
    };
    let result =
        (|| -> Result<()> {
            let selector = KindSelector::read(value)?;
            let tree = tree.context("a kind selector needs a commit tree")?;
            let mut errors = vec![];
            for file in &tree.files {
                let (package, modules) = tree.position(file.path);
                if selector
                    .crate_name()
                    .is_some_and(|wanted| package != Some(wanted))
                {
                    continue;
                }
                let sql = file.path.ends_with(".sql");
                if sql
                    && (!selector.is_sql()
                        || !Path::new(file.path)
                            .file_stem()
                            .and_then(|stem| stem.to_str())
                            .is_some_and(|stem| selector.accepts_sql_file(stem)))
                {
                    continue;
                }
                let source = file.source.get_or_init(|| {
                    let bytes = git_bytes(tree.repo, &["cat-file", "blob", file.blob], &[], None)?;
                    if sql {
                        SqlFile::parse(String::from_utf8(bytes).context("SQL source is not UTF-8")?)
                            .map(Source::Sql)
                    } else {
                        RustSource::parse(
                            std::str::from_utf8(&bytes).context("Rust source is not UTF-8")?,
                        )
                        .map(Source::Rust)
                    }
                });
                match source {
                    Ok(source) => {
                        let matches = match source {
                            Source::Rust(src) => src.find(&selector, package, &modules),
                            Source::Sql(src) => src.find(&selector, package),
                        };
                        found.matches.extend(matches.into_iter().map(
                            |(start_line, end_line, node)| Match {
                                name: name.to_owned(),
                                selector_index,
                                file: file.path.to_owned(),
                                start_line,
                                end_line,
                                blob_sha: file.blob.to_owned(),
                                node_sha256: crate::pins::sha256(node),
                            },
                        ))
                    }
                    Err(e) => errors.push(format!("{}: {e:#}", file.path)),
                }
            }
            if found.matches.is_empty() {
                errors.push("resolves to nothing (0 matches)".into());
            } else if selector.expects_one() && found.matches.len() > 1 {
                let candidates: Vec<_> = found
                    .matches
                    .iter()
                    .map(|m| format!("{}:{}", m.file, m.start_line))
                    .collect();
                errors.push(format!(
                    "expected one match, found {}: {}",
                    candidates.len(),
                    candidates.join(", ")
                ));
            }
            ensure!(errors.is_empty(), "{}", errors.join("; "));
            Ok(())
        })();
    found.why = result.err().map(|e| format!("{e:#}"));
    found
}

/// Refuses, naming each selector, file and lines, what a cut cannot be made from: a selector of
/// one of `cited` that finds nothing, and two selectors (of one name, of two, or of two qualities)
/// whose places overlap, whether or not any change falls in the overlap. A name of `cited` the
/// registry does not hold is refused too. Pure: the cut derivation calls it before cutting, and
/// fails when it does. A pathless selector must also satisfy its expected match count and have
/// clean syntax in its candidate files.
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
            if s.pathless {
                if let Some(why) = &s.why {
                    bad.push(format!("{n} selector {i} ({}): {why}", s.kind));
                }
            } else if s.places.is_empty() {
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
    let entries = match path.map(std::fs::read_to_string) {
        Some(Ok(text)) => {
            let path = path.expect("read a registry path");
            jsonl_entries(&text)
                .map_err(|e| anyhow!("{}: {e:#}", path.display()))?
                .into_values()
                .collect()
        }
        Some(Err(e)) if e.kind() != ErrorKind::NotFound => {
            let path = path.expect("read a registry path");
            return Err(e).with_context(|| format!("read {}", path.display()));
        }
        _ => match show(FILE) {
            None => return Ok(Names::new()),
            Some(text) => tokens(&text)?,
        },
    };
    if entries
        .iter()
        .any(|e| e.value.iter().flatten().any(|s| s.get("kind").is_some()))
    {
        let listing = git_bytes(repo, &["ls-tree", "-r", "-z", commit], &[], None)?;
        let listing = std::str::from_utf8(&listing).context("read paths in the commit tree")?;
        let tree = SourceTree::read(repo, listing)?;
        Ok(resolve_entries(entries, show, Some(&tree)))
    } else {
        Ok(resolve_entries(entries, show, None))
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
        let names = resolve_entries(entries.into_values(), |_| Some("code".into()), None);
        assert_eq!(names["pay.orders"].places, [("new.rs".to_string(), 1, 1)]);

        let entries = jsonl_entries(&format!("{text}\n{retired}")).unwrap();
        assert!(resolve_entries(entries.into_values(), |_| None, None).is_empty());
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

#[cfg(test)]
mod rust_tests {
    use super::*;
    use serde_json::json;

    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q"], &[], None).unwrap();
        for (name, text) in files {
            let path = repo.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(repo, &["add", "."], &[], None).unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=Names test",
                "-c",
                "user.email=names@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "test tree",
            ],
            &[],
            None,
        )
        .unwrap();
        temp
    }

    fn registry(root: &Path, selectors: &[(&str, Value)]) -> PathBuf {
        let path = root.join("names.jsonl");
        let text: String = selectors
            .iter()
            .map(|(name, selector)| format!("{}\n", json!({"name": name, "value": [selector]})))
            .collect();
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn rust_kinds_match_items_and_pin_their_spans() {
        let code = concat!(
            "mod types {\n",
            "    pub struct A<T>(T);\n",
            "    pub enum B { V }\n",
            "    pub trait T<X> {}\n",
            "}\n",
            "mod inner {\n",
            "    impl super::types::T<u8> for super::types::A<u8> {\n",
            "        fn outer() { fn nested() {} }\n",
            "    }\n",
            "}\n",
            "const C: u8 = 1;\n",
            "\n",
            "/// Async smoke test\n",
            "#[tokio :: test]\n",
            "async fn smoke() {}\n",
            "\n",
            "#[cfg( test )]\n",
            "mod tests {}\n",
            "#[test]\n",
            "fn ordinary() {}\n",
        );
        let d = repo(&[("src/a/mod.rs", code)]);
        let p = d.path();
        let file = registry(
            p,
            &[
                ("struct", json!({"kind": "struct", "name": "A"})),
                ("enum", json!({"kind": "enum", "name": "B"})),
                ("trait", json!({"kind": "trait", "name": "T"})),
                ("impl", json!({"kind": "impl", "of": "A", "for": "T"})),
                (
                    "fn",
                    json!({"kind": "fn", "name": "nested", "in": [
                        {"module": "a"}, {"module": "inner"}, {"impl": "A"}, {"fn": "outer"}
                    ]}),
                ),
                ("const", json!({"kind": "const", "name": "C"})),
                ("async", json!({"kind": "test", "name": "smoke"})),
                ("module", json!({"kind": "test", "name": "tests"})),
                ("ordinary", json!({"kind": "test", "name": "ordinary"})),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        let blob = git(p, &["rev-parse", "HEAD:src/a/mod.rs"], &[], None).unwrap();
        for (name, start, end) in [
            ("struct", 2, 2),
            ("enum", 3, 3),
            ("trait", 4, 4),
            ("impl", 7, 9),
            ("fn", 8, 8),
            ("const", 11, 11),
            ("async", 13, 15),
            ("module", 17, 18),
            ("ordinary", 19, 20),
        ] {
            check(&names, &[name]).unwrap();
            let hits = &names[name].selectors[0].matches;
            assert_eq!(hits.len(), 1, "{name}");
            let hit = &hits[0];
            assert_eq!((&*hit.name, hit.selector_index), (name, 0));
            assert_eq!(
                (&*hit.file, hit.start_line, hit.end_line),
                ("src/a/mod.rs", start, end)
            );
            assert_eq!(hit.blob_sha, blob.trim());
            assert!(names[name].places.is_empty());
        }
        assert_eq!(
            names["async"].selectors[0].matches[0].node_sha256,
            crate::pins::sha256("async fn smoke() {}")
        );
    }

    #[test]
    fn sql_kinds_resolve_statement_lines_and_whole_migration_elements() {
        let rust = concat!(
            "pub const MIGRATIONS: &[&str] = &[\n",
            "    \"CREATE TABLE IF NOT EXISTS artifacts (\n",
            "       id INTEGER PRIMARY KEY\n",
            "    );\n",
            "    CREATE TABLE versions (id INTEGER DEFAULT 0);\n",
            "    CREATE TABLE events (message TEXT DEFAULT ';');\",\n",
            "    r#\"CREATE TABLE sessions (id INTEGER);\n",
            "    ALTER TABLE artifacts ADD COLUMN title TEXT;\n",
            "    CREATE INDEX titles ON artifacts (title)\"#,\n",
            "];\n",
            "const OTHER_MIGRATIONS: [&str; 1] = [\"CREATE INDEX versions_id ON versions (id)\"];\n",
            "const QUERY: &str = \"CREATE TABLE ghost (id INT); this is not SQL\";\n",
            "const STRINGS: [&str; 1] = [\"CREATE TABLE other (id INT)\"];\n",
            "const ESCAPED: &str = \"SELECT 'é';\\nCREATE TABLE \\\"quoted\\\" (id INT);\n",
            "    CREATE TABLE last (id INT)\";\n",
        );
        let path = "app_data/migrations.rs";
        let d = repo(&[(path, rust)]);
        let file = registry(
            d.path(),
            &[
                ("artifacts", json!({"kind": "table", "name": "artifacts"})),
                (
                    "versions",
                    json!({"kind": "table", "pattern": "^versions$"}),
                ),
                ("sessions", json!({"kind": "table", "name": "sessions"})),
                (
                    "creates",
                    json!({"kind": "migration", "creates": "versions"}),
                ),
                (
                    "alters",
                    json!({"kind": "migration", "alters": "artifacts"}),
                ),
                ("index", json!({"kind": "migration", "alters": "versions"})),
                ("quoted", json!({"kind": "table", "name": "quoted"})),
                ("last", json!({"kind": "table", "name": "last"})),
                ("missing", json!({"kind": "table", "name": "ghost"})),
                ("other", json!({"kind": "migration", "creates": "other"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        for (name, start, last, text) in [
            (
                "artifacts",
                2,
                4,
                "CREATE TABLE IF NOT EXISTS artifacts (\n       id INTEGER PRIMARY KEY\n    );",
            ),
            (
                "versions",
                5,
                5,
                "CREATE TABLE versions (id INTEGER DEFAULT 0);",
            ),
            ("sessions", 7, 7, "CREATE TABLE sessions (id INTEGER);"),
            (
                "creates",
                2,
                6,
                "\"CREATE TABLE IF NOT EXISTS artifacts (\n       id INTEGER PRIMARY KEY\n    );\n    CREATE TABLE versions (id INTEGER DEFAULT 0);\n    CREATE TABLE events (message TEXT DEFAULT ';');\"",
            ),
            (
                "alters",
                7,
                9,
                "r#\"CREATE TABLE sessions (id INTEGER);\n    ALTER TABLE artifacts ADD COLUMN title TEXT;\n    CREATE INDEX titles ON artifacts (title)\"#",
            ),
            (
                "index",
                11,
                11,
                "\"CREATE INDEX versions_id ON versions (id)\"",
            ),
            ("quoted", 14, 14, "CREATE TABLE \\\"quoted\\\" (id INT);"),
            ("last", 15, 15, "CREATE TABLE last (id INT)"),
        ] {
            check(&names, &[name]).unwrap();
            let hits = &names[name].selectors[0].matches;
            assert_eq!(hits.len(), 1);
            let hit = &hits[0];
            assert_eq!(
                (hit.file.as_str(), hit.start_line, hit.end_line),
                (path, start, last)
            );
            assert_eq!(hit.node_sha256, crate::pins::sha256(text), "{name}");
        }
        for name in ["missing", "other"] {
            let error = check(&names, &[name]).unwrap_err().to_string();
            assert!(error.contains("resolves to nothing"), "{error}");
        }
    }

    #[test]
    fn sql_files_participate_in_ambiguity_and_crate_scope() {
        let sql = "-- migration\n\nCREATE TABLE credit_orders (\n  id INTEGER\n);\n\n";
        let migration = "store/migrations/001_create_orders.sql";
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (migration, sql),
            (
                "tests/fixtures/schema.sql",
                "CREATE TABLE credit_orders (id INTEGER);\n",
            ),
        ]);
        let file = registry(
            d.path(),
            &[
                (
                    "ambiguous",
                    json!({"kind": "table", "name": "credit_orders"}),
                ),
                (
                    "table",
                    json!({"kind": "table", "name": "credit_orders", "in": [{"crate": "store"}]}),
                ),
                (
                    "migration",
                    json!({"kind": "migration", "creates": "credit_orders"}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        check(&names, &["table", "migration"]).unwrap();
        let table = &names["table"].selectors[0].matches[0];
        assert_eq!(
            (table.file.as_str(), table.start_line, table.end_line),
            (migration, 3, 5)
        );
        let unit = &names["migration"].selectors[0].matches[0];
        assert_eq!(
            (unit.file.as_str(), unit.start_line, unit.end_line),
            (migration, 1, 6)
        );
        assert_eq!(unit.node_sha256, crate::pins::sha256(sql));
        let error = check(&names, &["ambiguous"]).unwrap_err().to_string();
        assert!(error.contains("expected one match, found 2"), "{error}");
        assert!(
            error.contains("store/migrations/001_create_orders.sql:3"),
            "{error}"
        );
        assert!(error.contains("tests/fixtures/schema.sql:1"), "{error}");
    }

    #[test]
    fn rust_freeze_uses_committed_packages_and_keeps_the_registry_byte_identical() {
        let d = repo(&[
            ("a/Cargo.toml", "[package]\nname = 'first'\n"),
            ("b/Cargo.toml", "[package]\nname = 'second'\n"),
            ("a/src/same.rs", "fn shared() {}\n"),
            ("b/src/same/mod.rs", "\nfn shared() {}\n"),
        ]);
        let p = d.path();
        std::fs::write(p.join("a/Cargo.toml"), "[package]\nname = 'dirty'\n").unwrap();
        std::fs::write(p.join("a/src/same.rs"), "broken checkout").unwrap();
        let file = registry(
            p,
            &[
                (
                    "one",
                    json!({"kind": "fn", "name": "shared", "in": [{"crate": "first"}, {"module": "same"}]}),
                ),
                ("both", json!({"kind": "fn", "pattern": "^shar"})),
                (
                    "ambiguous",
                    json!({"kind": "fn", "name": "shared", "expect": "one"}),
                ),
                ("missing", json!({"kind": "fn", "name": "absent"})),
            ],
        );
        let before = std::fs::read(&file).unwrap();
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        check(&names, &["one", "both"]).unwrap();
        assert_eq!(names["one"].selectors[0].matches[0].file, "a/src/same.rs");
        assert_eq!(names["both"].selectors[0].matches.len(), 2);
        let error = check(&names, &["ambiguous", "missing"])
            .unwrap_err()
            .to_string();
        for expected in [
            "ambiguous selector 0",
            "a/src/same.rs:1",
            "b/src/same/mod.rs:2",
            "missing selector 0 (fn): resolves to nothing",
        ] {
            assert!(error.contains(expected), "{error}");
        }
        assert_eq!(std::fs::read(file).unwrap(), before);
    }

    #[test]
    fn rust_freeze_refuses_an_unclean_candidate_even_with_a_match() {
        let d = repo(&[("bad.rs", "fn broken(\n"), ("good.rs", "fn valid() {}\n")]);
        let file = registry(
            d.path(),
            &[("valid", json!({"kind": "fn", "name": "valid"}))],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        assert_eq!(names["valid"].selectors[0].matches.len(), 1);
        let error = check(&names, &["valid"]).unwrap_err().to_string();
        assert!(
            error.contains("valid selector 0 (fn): bad.rs: rust does not parse cleanly"),
            "{error}"
        );
    }

    #[test]
    fn the_derived_plan_pins_matches_even_when_no_hunk_is_cut() {
        let d = repo(&[("a.rs", "fn first() {}\nfn second() {}\n")]);
        let records = crate::qual::parse(
            r#"{"metabox":"1","type":"annotation","subject":"symbol","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"intent","body":{"kind":"intent","summary":"A symbol","tags":["quality:symbol"]}}"#,
        );
        let frozen = |name| {
            let file = registry(d.path(), &[("symbol", json!({"kind": "fn", "name": name}))]);
            let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
            crate::plan::from_intents(&[], &records, "main", None, &[], &names, "HEAD").unwrap()
        };
        let (first, report) = frozen("first");
        let cut = crate::cut::Cut::parse(&first).unwrap();
        assert!(cut.slices.is_empty());
        assert_eq!(report.matches.len(), 1);
        assert_eq!(cut.matches["symbol"], report.matches);
        let (second, report) = frozen("second");
        assert_eq!(report.matches[0].start_line, 2);
        assert_ne!(crate::pins::sha256(&first), crate::pins::sha256(&second));
    }

    #[test]
    fn jsonl_kind_selectors_report_forbidden_keys_and_line_numbers() {
        for key in ["path", "line", "span", "sha", "exact", "prefix", "query"] {
            let text = format!(
                "{{\"name\":\"group\"}}\n{}",
                json!({"name": "group.member", "value": [{"kind": "fn", "name": "x", (key): "a.rs"}]})
            );
            let error = jsonl_entries(&text).unwrap_err().to_string();
            assert!(error.contains("line 2"), "{error}");
            assert!(error.contains(&format!("key {key:?}")), "{error}");
        }
    }
}
