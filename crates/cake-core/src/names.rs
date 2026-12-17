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
//! file does not parse cleanly, finds nothing and says so. Pathless `kind` selectors
//! read only the candidate files whose text holds the name they look for: a file that never
//! names it has no match and cannot hide one, so it is not parsed, and a file of those that does
//! not parse cleanly refuses the selector. A selector no name narrows (a `test` title, a
//! `pattern`) reads every candidate instead, so a TypeScript or JavaScript file of them that does
//! not parse cleanly is skipped, not read, and named in the derived plan with its first error
//! line; the selector still refuses when nothing else matches. Those selectors
//! pin matches in the derived plan. A `refined_by` query only narrows places inside its
//! selector's (a SQL statement inside a Rust
//! string): no hunk meets the refined place without meeting the outer one, so the outer place is
//! what a cut reads and `refined_by` is not run.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::selector::attachments::{self, Span};
use crate::selector::{
    KindSelector, Lang, MarkdownSource, RustSource, ScriptSource, SqlFile, Unclean, WholeFile,
    find_places,
};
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
    /// Data named by both a matched and an unmatched item in the same source scope.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub shared_data: BTreeSet<String>,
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
    /// The TypeScript or JavaScript files a `test` or `pattern` selector did not read because
    /// they do not parse cleanly, each as `path:line` of its first syntax error.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_unclean: Vec<String>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attached: bool,
}

impl Match {
    fn new(
        name: &str,
        selector_index: usize,
        file: (&str, &str),
        (start_line, end_line, text): Span<'_>,
        attached: bool,
    ) -> Self {
        Self {
            name: name.to_owned(),
            selector_index,
            file: file.0.to_owned(),
            start_line,
            end_line,
            blob_sha: file.1.to_owned(),
            node_sha256: crate::pins::sha256(text),
            attached,
        }
    }

    pub(crate) fn sort(matches: &mut [Self]) {
        matches.sort_by(|a, b| (&a.file, a.start_line).cmp(&(&b.file, b.start_line)));
    }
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
        let mut hits = Vec::new();
        for (index, selector) in selectors.iter().enumerate() {
            if selector.get("kind").is_some() {
                let found = resolve_kind(tree, &name, index, selector, &mut hits);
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
        if let Some(tree) = tree {
            attach(tree, &name, &mut p.selectors, &mut hits);
            attach_data(tree, &name, &mut p, &hits);
        }
        out.insert(name, p);
    }
    out
}

struct SourceFile<'a> {
    path: &'a str,
    blob: &'a str,
    kind: FileKind,
    source: OnceCell<Result<Source>>,
    data_paths: OnceCell<Vec<(Range<usize>, String)>>,
    text: OnceCell<Option<String>>,
}

#[derive(Clone, Copy)]
enum FileKind {
    Rust,
    Sql,
    Script { tsx: bool },
    Svelte,
    Workflow,
    Markdown,
}

impl FileKind {
    fn of(path: &str) -> Option<Self> {
        let (stem, ext) = path.rsplit_once('.')?;
        match ext {
            "rs" => Some(Self::Rust),
            "sql" => Some(Self::Sql),
            "ts" | "mts" | "cts" | "mjs" | "cjs" | "js" => Some(Self::Script { tsx: false }),
            "tsx" => Some(Self::Script { tsx: true }),
            "svelte" => Some(Self::Svelte),
            "md" => Some(Self::Markdown),
            "yml" | "yaml"
                if stem
                    .strip_prefix(".github/workflows/")
                    .is_some_and(|name| !name.is_empty() && !name.contains('/')) =>
            {
                Some(Self::Workflow)
            }
            _ => None,
        }
    }
}

enum Source {
    Rust(RustSource),
    Sql(SqlFile),
    Script(ScriptSource),
    Whole(WholeFile),
    Markdown(MarkdownSource),
}

impl SourceFile<'_> {
    fn stem(&self) -> &str {
        Path::new(self.path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
    }

    fn accepts(&self, selector: &KindSelector) -> bool {
        match self.kind {
            FileKind::Rust => selector.accepts_rust(),
            FileKind::Sql => {
                selector.package_name().is_none()
                    && selector.is_sql()
                    && selector.accepts_sql_file(self.stem())
            }
            FileKind::Script { tsx } => selector.accepts_script(tsx, self.stem()),
            FileKind::Svelte => selector.accepts_component_file(self.stem()),
            FileKind::Markdown => selector.accepts_markdown(self.stem()),
            FileKind::Workflow => {
                selector.is_workflow()
                    && selector.crate_name().is_none()
                    && selector.package_name().is_none()
            }
        }
    }

    /// Whether the file's text holds `word` anywhere. A file that cannot be read is taken to
    /// hold it.
    fn mentions(&self, repo: &Path, word: &str) -> bool {
        self.text
            .get_or_init(|| {
                let bytes = git_bytes(repo, &["cat-file", "blob", self.blob], &[], None).ok()?;
                String::from_utf8(bytes).ok()
            })
            .as_deref()
            .is_none_or(|text| text.contains(word))
    }

    fn parse(&self, repo: &Path) -> &Result<Source> {
        self.source.get_or_init(|| {
            let bytes = git_bytes(repo, &["cat-file", "blob", self.blob], &[], None)?;
            let text = String::from_utf8(bytes).context("source is not UTF-8")?;
            match self.kind {
                FileKind::Rust => RustSource::parse(&text).map(Source::Rust),
                FileKind::Sql => SqlFile::parse(text).map(Source::Sql),
                FileKind::Script { tsx } => ScriptSource::parse(&text, tsx).map(Source::Script),
                FileKind::Svelte => WholeFile::svelte(text, self.stem()).map(Source::Whole),
                FileKind::Workflow => WholeFile::workflow(text).map(Source::Whole),
                FileKind::Markdown => Ok(Source::Markdown(MarkdownSource::parse(text))),
            }
        })
    }
}

struct NpmManifest<'a> {
    blob: &'a str,
    name: OnceCell<Result<Option<String>>>,
}

struct SourceTree<'a> {
    repo: &'a Path,
    files: Vec<SourceFile<'a>>,
    packages: BTreeMap<&'a str, String>,
    npm: BTreeMap<&'a str, NpmManifest<'a>>,
    cargo_dirs: BTreeSet<&'a str>,
    data: BTreeMap<&'a str, DataFile<'a>>,
}

struct DataFile<'a> {
    blob: &'a str,
    text: OnceCell<Option<String>>,
}

impl<'a> SourceTree<'a> {
    fn read(repo: &'a Path, listing: &'a str) -> Result<Self> {
        let mut files = vec![];
        let mut packages = BTreeMap::new();
        let mut npm = BTreeMap::new();
        let mut cargo_dirs = BTreeSet::new();
        let mut data = BTreeMap::new();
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
            let (dir, leaf) = path.rsplit_once('/').unwrap_or(("", path));
            if let Some(kind) = FileKind::of(path) {
                files.push(SourceFile {
                    path,
                    blob,
                    kind,
                    source: OnceCell::new(),
                    data_paths: OnceCell::new(),
                    text: OnceCell::new(),
                });
                // A Markdown document can also be data read by a matched test.
                if !matches!(kind, FileKind::Markdown) {
                    continue;
                }
            }
            if leaf == "package.json" {
                npm.insert(
                    dir,
                    NpmManifest {
                        blob,
                        name: OnceCell::new(),
                    },
                );
            } else if leaf == "Cargo.toml" {
                cargo_dirs.insert(dir);
                let text = git(repo, &["cat-file", "blob", blob], &[], None)?;
                let manifest: toml::Table = toml::from_str(&text)
                    .with_context(|| format!("read {path} at the frozen commit"))?;
                if let Some(name) = manifest
                    .get("package")
                    .and_then(|package| package.get("name"))
                    .and_then(toml::Value::as_str)
                {
                    packages.insert(dir, name.to_owned());
                }
            }
            data.insert(
                path,
                DataFile {
                    blob,
                    text: OnceCell::new(),
                },
            );
        }
        files.sort_by_key(|file| file.path);
        Ok(Self {
            repo,
            files,
            packages,
            npm,
            cargo_dirs,
            data,
        })
    }

    fn manifest_dir(&self, path: &str, rust: bool) -> Option<&'a str> {
        Path::new(path).ancestors().skip(1).find_map(|dir| {
            let dir = dir.to_str()?;
            if rust {
                self.cargo_dirs.get(dir).copied()
            } else {
                self.npm.get_key_value(dir).map(|(dir, _)| *dir)
            }
        })
    }

    fn paths_in<'f>(&self, file: &'f SourceFile<'a>) -> &'f [(Range<usize>, String)] {
        file.data_paths.get_or_init(|| {
            if matches!(file.kind, FileKind::Markdown) {
                return Vec::new();
            }
            let Some((root, src)) = file.parse(self.repo).as_ref().ok().and_then(Source::syntax)
            else {
                return Vec::new();
            };
            let rust = matches!(file.kind, FileKind::Rust);
            let directory = Path::new(file.path)
                .parent()
                .unwrap_or_else(|| Path::new(""));
            let crate_root = rust.then(|| self.manifest_dir(file.path, true)).flatten();
            attachments::data_paths(root, src, directory, crate_root.map(Path::new), rust)
        })
    }

    fn data_scope(&self, file: &SourceFile<'a>) -> (bool, &'a str) {
        let rust = matches!(file.kind, FileKind::Rust);
        (
            rust,
            self.manifest_dir(file.path, rust).unwrap_or(file.path),
        )
    }

    fn data_at(&self, path: &str) -> impl Iterator<Item = &'a str> + '_ {
        let exact = self.data.get_key_value(path).map(|(path, _)| *path);
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}/")
        };
        exact.into_iter().chain(
            self.data
                .range::<str, _>((
                    std::ops::Bound::Included(prefix.as_str()),
                    std::ops::Bound::Unbounded,
                ))
                .map(|(path, _)| *path)
                .take_while(move |path| path.starts_with(&prefix)),
        )
    }

    fn npm_package(&self, path: &str) -> Result<Option<&str>> {
        let manifest = Path::new(path).ancestors().skip(1).find_map(|dir| {
            let dir = dir.to_str()?;
            self.npm.get(dir).map(|manifest| (dir, manifest))
        });
        let Some((dir, manifest)) = manifest else {
            return Ok(None);
        };
        let name = manifest.name.get_or_init(|| {
            let bytes = git_bytes(self.repo, &["cat-file", "blob", manifest.blob], &[], None)?;
            let manifest: Value = serde_json::from_slice(&bytes)?;
            Ok(manifest
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned))
        });
        match name {
            Ok(name) => Ok(name.as_deref()),
            Err(error) => {
                let path = Path::new(dir).join("package.json");
                bail!("read {} at the frozen commit: {error:#}", path.display())
            }
        }
    }

    fn rust_package(&self, path: &str) -> Option<(&str, &str)> {
        Path::new(path).ancestors().skip(1).find_map(|dir| {
            let (dir, name) = self.packages.get_key_value(dir.to_str()?)?;
            Some((*dir, name.as_str()))
        })
    }

    fn rust_modules<'p>(path: &'p str, package: Option<(&str, &str)>) -> Vec<&'p str> {
        let file = Path::new(path);
        let under_root = match package {
            Some((dir, _)) => file
                .strip_prefix(Path::new(dir).join("src"))
                .ok()
                .or_else(|| file.strip_prefix(Path::new(dir).join("tests")).ok()),
            None => path
                .strip_prefix("src/")
                .or_else(|| path.split_once("/src/").map(|(_, tail)| tail))
                .map(Path::new),
        };
        let mut modules = vec![];
        if let Some(relative) = under_root.and_then(Path::to_str) {
            if !matches!(relative, "lib.rs" | "main.rs") {
                let path = relative
                    .strip_suffix("/mod.rs")
                    .or_else(|| relative.strip_suffix(".rs"));
                modules.extend(path.into_iter().flat_map(|p| p.split('/')));
            }
        }
        modules
    }
}

struct SyntaxHit<'a> {
    file: &'a SourceFile<'a>,
    bytes: Range<usize>,
    first_line: usize,
    selector_index: usize,
    module_file: bool,
}

impl Source {
    fn syntax(&self) -> Option<(tree_sitter::Node<'_>, &str)> {
        match self {
            Self::Rust(src) => Some(src.syntax()),
            Self::Script(src) => Some(src.syntax()),
            // A Svelte component match already covers the whole file.
            _ => None,
        }
    }
}

fn module_path(path: &Path) -> PathBuf {
    if path.file_name().is_some_and(|name| name == "mod.rs") {
        path.parent().unwrap_or(Path::new("")).into()
    } else {
        path.with_extension("")
    }
}

fn module_directory(path: &Path, package: Option<(&str, &str)>) -> PathBuf {
    let parent = path.parent().unwrap_or(Path::new(""));
    let target_root = package.is_some_and(|(dir, _)| {
        let relative = parent.strip_prefix(dir).ok();
        ["tests", "examples", "benches", "src/bin"]
            .iter()
            .any(|dir| relative == Some(Path::new(dir)))
    });
    if target_root
        || path
            .file_name()
            .is_some_and(|name| name == "lib.rs" || name == "main.rs")
    {
        parent.into()
    } else {
        module_path(path)
    }
}

fn attach(tree: &SourceTree<'_>, name: &str, selectors: &mut [Found], hits: &mut [SyntaxHit<'_>]) {
    hits.sort_by_key(|hit| (hit.file.path, hit.bytes.start, hit.selector_index));
    let mut additions = Vec::new();
    for items in hits.chunk_by(|a, b| a.file.path == b.file.path) {
        let file = items[0].file;
        let Some((root, src)) = file.parse(tree.repo).as_ref().ok().and_then(Source::syntax) else {
            continue;
        };
        let spans: Vec<_> = items
            .iter()
            .map(|item| attachments::item_bytes(root, &item.bytes, item.first_line))
            .collect();
        let rust = matches!(file.kind, FileKind::Rust);
        // Whole-file matches already own every import and comment in this file.
        if !spans
            .iter()
            .any(|span| span.start == 0 && span.end == src.len())
        {
            additions.extend(
                attachments::imports(root, src, &spans, rust)
                    .into_iter()
                    .map(|(i, span)| (items[i].selector_index, file, span)),
            );
            for item in items {
                if let Some(span) = attachments::comments(root, src, &item.bytes, item.first_line) {
                    additions.push((item.selector_index, file, span));
                }
            }
        }
        if let Some(item) = items.iter().find(|item| item.module_file) {
            let target = Path::new(file.path);
            let package = tree.rust_package(file.path);
            for parent in tree.files.iter().filter(|parent| {
                parent.path != file.path
                    && matches!(parent.kind, FileKind::Rust)
                    && tree.rust_package(parent.path) == package
            }) {
                let path = Path::new(parent.path);
                let dir = module_directory(path, package);
                if let Ok(Source::Rust(source)) = parent.parse(tree.repo) {
                    let (root, src) = source.syntax();
                    if !target.starts_with(&dir) && !src.contains("path") {
                        continue;
                    }
                    additions.extend(
                        attachments::module_declarations(root, src, path, &dir, target)
                            .into_iter()
                            .map(|span| (item.selector_index, parent, span)),
                    );
                }
            }
        }
    }
    additions.sort_by_key(|(index, file, (first, _, _))| (file.path, *first, *index));
    for (index, file, span) in additions {
        if !selectors
            .iter()
            .flat_map(|selector| &selector.matches)
            .any(|hit| hit.file == file.path && hit.start_line <= span.1 && span.0 <= hit.end_line)
        {
            selectors[index].matches.push(Match::new(
                name,
                index,
                (file.path, file.blob),
                span,
                true,
            ));
        }
    }
    for selector in selectors {
        Match::sort(&mut selector.matches);
    }
}

/// Whether a data path a literal names is narrow enough to follow the item: never the repo root
/// or outside it, never a crate or package directory as a whole, and never a directory that holds
/// the naming file's own crate or package (`".."`, `"../.."` from a test would name everything).
/// A sibling crate's fixture directory (`../clax-core/tests/toolpath`) is narrow enough.
fn narrow_data_path(tree: &SourceTree<'_>, scope: &str, file: &str, path: &str) -> bool {
    let dir = if scope == file {
        Path::new(file).parent().and_then(Path::to_str).unwrap_or("")
    } else {
        scope
    };
    let holds = |outer: &str, inner: &str| {
        outer == inner || inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with('/'))
    };
    !(path.is_empty()
        || path == "."
        || path.starts_with("..")
        || holds(path, dir)
        || tree.cargo_dirs.contains(path)
        || tree.npm.contains_key(path))
}

fn attach_data<'a>(tree: &SourceTree<'a>, name: &str, places: &mut Places, hits: &[SyntaxHit<'a>]) {
    let within = |hit: &SyntaxHit<'_>, bytes: &Range<usize>| {
        hit.bytes.start <= bytes.start && bytes.end <= hit.bytes.end
    };
    let mut scopes: BTreeMap<_, BTreeMap<_, _>> = BTreeMap::new();
    for items in hits.chunk_by(|a, b| a.file.path == b.file.path) {
        let file = items[0].file;
        let eligible: Vec<_> = items
            .iter()
            .filter(|hit| {
                matches!(
                    places.selectors[hit.selector_index].kind.as_str(),
                    // a test, a module, or a fn: the helper a test reads its data through, or
                    // the code that embeds it (`include_str!`)
                    "test" | "module" | "fn"
                )
            })
            .collect();
        if eligible.is_empty() {
            continue;
        }
        let scope = tree.data_scope(file);
        for (bytes, path) in tree.paths_in(file) {
            // a literal naming the repo, a whole crate or package, or a directory holding the
            // test's own crate names more than the test's data ([`narrow_data_path`])
            if !narrow_data_path(tree, scope.1, file.path, path) {
                continue;
            }
            if let Some(owner) = eligible.iter().find(|hit| within(hit, bytes)) {
                for path in tree.data_at(path) {
                    scopes
                        .entry(scope)
                        .or_default()
                        .entry(path)
                        .or_insert(owner.selector_index);
                }
            }
        }
    }
    if scopes.is_empty() {
        return;
    }

    let mut shared = BTreeSet::new();
    let mut owners = BTreeMap::new();
    for file in &tree.files {
        if !matches!(file.kind, FileKind::Rust | FileKind::Script { .. }) {
            continue;
        }
        let scope = tree.data_scope(file);
        let Some(candidates) = scopes.get(&scope) else {
            continue;
        };
        let first = hits.partition_point(|hit| hit.file.path < file.path);
        let items = hits[first..]
            .iter()
            .take_while(|hit| hit.file.path == file.path);
        for (bytes, path) in tree.paths_in(file) {
            // A read outside the matched items shares data only through a narrow path:
            // a URL such as "/" or a ".." names the whole scope, not a file in it.
            if narrow_data_path(tree, scope.1, file.path, path)
                && !items.clone().any(|hit| within(hit, bytes))
            {
                shared.extend(
                    tree.data_at(path)
                        .filter(|path| candidates.contains_key(path)),
                );
            }
        }
    }
    for candidates in scopes.into_values() {
        for (path, index) in candidates {
            owners.entry(path).or_insert(index);
        }
    }
    for (path, index) in owners {
        if shared.contains(path) {
            places.shared_data.insert(path.to_owned());
            places.notes.push(format!("shared data: {path}"));
        } else {
            let data = &tree.data[path];
            let text = data.text.get_or_init(|| {
                let bytes =
                    git_bytes(tree.repo, &["cat-file", "blob", data.blob], &[], None).ok()?;
                String::from_utf8(bytes).ok()
            });
            if let Some(text) = text {
                let span = (1, text.lines().count().max(1), text.as_str());
                places.selectors[index].matches.push(Match::new(
                    name,
                    index,
                    (path, data.blob),
                    span,
                    true,
                ));
            }
        }
    }
    for selector in &mut places.selectors {
        Match::sort(&mut selector.matches);
    }
}

fn resolve_kind<'a>(
    tree: Option<&'a SourceTree<'a>>,
    name: &str,
    selector_index: usize,
    value: &Value,
    hits: &mut Vec<SyntaxHit<'a>>,
) -> Found {
    let mut found = Found {
        kind: str_of(value, "kind"),
        pathless: true,
        ..Found::default()
    };
    let first_hit = hits.len();
    let result = (|| -> Result<()> {
        let selector = KindSelector::read(value)?;
        let tree = tree.context("a kind selector needs a commit tree")?;
        let mut errors = vec![];
        let mut skipped = vec![];
        let mut handlers = BTreeSet::new();
        let mut pin = |file: &'a SourceFile<'a>, span: Span<'a>, module_file| {
            found.matches.push(Match::new(
                name,
                selector_index,
                (file.path, file.blob),
                span,
                false,
            ));
            if let Some((_, src)) = file.parse(tree.repo).as_ref().ok().and_then(Source::syntax) {
                let offset = span.2.as_ptr() as usize - src.as_ptr() as usize;
                hits.push(SyntaxHit {
                    file,
                    bytes: offset..offset + span.2.len(),
                    first_line: span.0,
                    selector_index,
                    module_file,
                });
            }
        };
        let mut count = 0;
        for file in tree.files.iter().filter(|f| f.accepts(&selector)) {
            let mut krate = None;
            let mut modules = Vec::new();
            let mut markdown_npm = None;
            let package = match file.kind {
                FileKind::Rust | FileKind::Sql => {
                    krate = tree.rust_package(file.path);
                    let package = krate.map(|(_, name)| name);
                    if selector
                        .crate_name()
                        .is_some_and(|wanted| package != Some(wanted))
                    {
                        continue;
                    }
                    modules = SourceTree::rust_modules(file.path, krate);
                    package
                }
                FileKind::Markdown => {
                    let crate_name = tree.rust_package(file.path).map(|(_, name)| name);
                    if selector.crate_name().is_some_and(|name| crate_name != Some(name)) {
                        continue;
                    }
                    if let Some(wanted) = selector.package_name() {
                        markdown_npm = tree.npm_package(file.path)?;
                        if markdown_npm != Some(wanted) {
                            continue;
                        }
                    }
                    crate_name
                }
                _ => {
                    if let Some(wanted) = selector.package_name() {
                        let package = tree.npm_package(file.path)?;
                        if package != Some(wanted) {
                            continue;
                        }
                        package
                    } else {
                        None
                    }
                }
            };
            // A file whose text never holds the name looked for has no match, and cannot hide
            // one if it does not parse: it is neither parsed nor walked.
            if matches!(file.kind, FileKind::Rust | FileKind::Script { .. })
                && selector
                    .name_in_text()
                    .is_some_and(|name| !file.mentions(tree.repo, name))
            {
                continue;
            }
            let module_file = selector.matches_module_file(package, &modules);
            let places = match file.parse(tree.repo) {
                Ok(Source::Rust(src)) if selector.is_route() => src
                    .routes(&selector, package, &modules)
                    .into_iter()
                    .map(|(span, handler)| {
                        if let Some(handler) = handler {
                            handlers.insert((krate.map(|(dir, _)| dir), handler));
                        }
                        span
                    })
                    .collect(),
                Ok(Source::Rust(src)) => src.find(&selector, package, &modules),
                Ok(Source::Sql(src)) => src.find(&selector, package),
                Ok(Source::Script(src)) => src.find(&selector, package),
                Ok(Source::Whole(src)) => src.find(&selector, package).into_iter().collect(),
                Ok(Source::Markdown(src)) => {
                    src.find(&selector, file.stem(), package, markdown_npm)
                }
                // a selector no text gate narrows reads every script, and does not hang on one
                // that does not parse: it is skipped and named in the plan, and the selector
                // still refuses when nothing else matches
                Err(e)
                    if selector.name_in_text().is_none()
                        && e.downcast_ref::<Unclean>().is_some() =>
                {
                    let line = e.downcast_ref::<Unclean>().map_or(0, |u| u.line);
                    skipped.push(format!("{}:{line}", file.path));
                    continue;
                }
                Err(e) => {
                    errors.push(format!("{}: {e:#}", file.path));
                    continue;
                }
            };
            count += places.len();
            for (index, span) in places.into_iter().enumerate() {
                pin(file, span, module_file && index == 0);
            }
        }
        if count > 0 && (!selector.expects_one() || count == 1) {
            for (dir, handler) in handlers {
                let mut candidates = Vec::new();
                for file in tree
                    .files
                    .iter()
                    .filter(|f| matches!(f.kind, FileKind::Rust))
                {
                    if tree.rust_package(file.path).map(|(dir, _)| dir) != dir {
                        continue;
                    }
                    if let Ok(Source::Rust(src)) = file.parse(tree.repo) {
                        candidates.extend(src.handlers(handler).map(|span| (file, span)));
                    }
                }
                match candidates.as_slice() {
                    [(file, span)] => pin(file, *span, false),
                    [] => {}
                    _ => {
                        let places: Vec<_> = candidates
                            .iter()
                            .map(|(file, (line, _, _))| format!("{}:{line}", file.path))
                            .collect();
                        errors.push(format!(
                            "ambiguous route handler {handler}: {}",
                            places.join(", ")
                        ));
                    }
                }
            }
        }
        found.skipped_unclean = skipped;
        if count == 0 && found.skipped_unclean.is_empty() {
            errors.push("resolves to nothing (0 matches)".into());
        } else if count == 0 {
            errors.push(format!(
                "resolves to nothing (0 matches); skipped unclean: {}",
                found.skipped_unclean.join(", ")
            ));
        } else if selector.expects_one() && count > 1 {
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
    if result.is_err() {
        hits.truncate(first_hit);
    }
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
    resolve_at(target_registry(target)?.as_deref(), repo, commit)
}

/// Resolve both trees against the same registry snapshot for an intent-derived cut.
/// Only kind matches are used to assign removed lines.
pub fn resolve_for_cut(
    target: Option<&str>,
    repo: &Path,
    base: &str,
    wip: &str,
) -> Result<(Names, Names)> {
    let mut entries = entries_at(target_registry(target)?.as_deref(), repo, wip)?;
    let at_wip = resolve_at_commit(entries.clone(), repo, wip)?;
    for entry in &mut entries {
        if let Some(selectors) = &mut entry.value {
            selectors.retain(|s| s.get("kind").is_some());
        }
    }
    entries.retain(|entry| entry.value.as_ref().is_some_and(|value| !value.is_empty()));
    let at_base = resolve_at_commit(entries, repo, base)?;
    Ok((at_base, at_wip))
}

fn target_registry(target: Option<&str>) -> Result<Option<PathBuf>> {
    let Some(target) = target else {
        return Ok(None);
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
    Ok(root.map(|dir| dir.join(owner).join(format!("{name}.jsonl"))))
}

fn resolve_at(path: Option<&Path>, repo: &Path, commit: &str) -> Result<Names> {
    resolve_at_commit(entries_at(path, repo, commit)?, repo, commit)
}

fn entries_at(path: Option<&Path>, repo: &Path, commit: &str) -> Result<Vec<Entry>> {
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
            None => Vec::new(),
            Some(text) => tokens(&text)?,
        },
    };
    Ok(entries)
}

fn resolve_at_commit(entries: Vec<Entry>, repo: &Path, commit: &str) -> Result<Names> {
    let show = |path: &str| git(repo, &["show", &format!("{commit}:{path}")], &[], None).ok();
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

/// The inclusive line ranges reached only by one registry, in old/new order.
pub type CoverageDifference = (Vec<String>, Vec<String>);

/// Compare the changed lines reached by two explicit JSONL registries.
pub fn compare(
    repo: &Path,
    old: &Path,
    new: &Path,
    base: &str,
    wip: &str,
    prefix: &str,
) -> Result<BTreeMap<String, CoverageDifference>> {
    let base = crate::tree::rev(repo, base)?;
    let wip = crate::tree::rev(repo, wip)?;
    let units = crate::tree::units(repo, &base, &wip)?;
    let read = |path: &Path| -> Result<_> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let entries = jsonl_entries(&text).map_err(|e| anyhow!("{}: {e:#}", path.display()))?;
        let entries: Vec<_> = entries
            .into_values()
            .filter(|entry| !entry.retired && entry.name.starts_with(prefix))
            .collect();
        let keys = entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<BTreeSet<_>>();
        let before = resolve_at_commit(entries.clone(), repo, &base)?;
        let after = resolve_at_commit(entries, repo, &wip)?;
        Ok((keys, before, after))
    };
    let (old_keys, old_base, old_wip) = read(old)?;
    let (new_keys, new_base, new_wip) = read(new)?;
    let changed: Vec<_> = units
        .iter()
        .map(|unit| {
            (
                unit.path.as_str(),
                crate::tree::TextFile::of(unit).old,
                crate::diff::lines(unit),
            )
        })
        .collect();
    let mut report = BTreeMap::new();
    for name in old_keys.union(&new_keys) {
        let mut old_only = BTreeSet::new();
        let mut new_only = BTreeSet::new();
        for (to, from, lines) in &changed {
            for line in lines {
                let (file, old_at, new_at) = if line.added {
                    (*to, &old_wip, &new_wip)
                } else {
                    (from.as_str(), &old_base, &new_base)
                };
                let reaches = |names: &Names| {
                    names
                        .get(name)
                        .is_some_and(|p| contains_line(p.all_places(), file, line.n))
                };
                match (reaches(old_at), reaches(new_at)) {
                    (true, false) => {
                        old_only.insert((file.to_owned(), line.added, line.n));
                    }
                    (false, true) => {
                        new_only.insert((file.to_owned(), line.added, line.n));
                    }
                    _ => {}
                }
            }
        }
        let ranges = |set: BTreeSet<(String, bool, usize)>| {
            crate::resolve::runs(
                set.iter()
                    .map(|(file, added, n)| (file.as_str(), *added, *n)),
            )
        };
        report.insert(name.clone(), (ranges(old_only), ranges(new_only)));
    }
    Ok(report)
}

impl Places {
    pub(crate) fn match_places(&self) -> impl Iterator<Item = (&str, usize, usize)> {
        self.selectors
            .iter()
            .flat_map(|s| &s.matches)
            .map(|m| (m.file.as_str(), m.start_line, m.end_line))
    }

    pub(crate) fn all_places(&self) -> impl Iterator<Item = (&str, usize, usize)> {
        self.places
            .iter()
            .map(|(file, first, last)| (file.as_str(), *first, *last))
            .chain(self.match_places())
    }
}

pub(crate) fn contains_line<'a>(
    places: impl IntoIterator<Item = (&'a str, usize, usize)>,
    file: &str,
    line: usize,
) -> bool {
    places
        .into_iter()
        .any(|(path, first, last)| path == file && (first..=last).contains(&line))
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
mod freeze_tests {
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
    fn markdown_sections_pin_headings_and_stop_at_the_next_peer() {
        let doc = concat!(
            "# Outer\n",
            "## Keep `markup` ##\n",
            "Intro.\n",
            "~~~\n",
            "## Inside a fence\n",
            "~~~\n",
            "### Child *heading*\n",
            "Nested.\n",
            "\n",
            "Peer\n",
            "----\n",
            "Peer body.\n",
            "# Next\n",
            "End without a newline",
        );
        let d = repo(&[("docs/contract.md", doc)]);
        let p = d.path();
        let file = registry(
            p,
            &[
                (
                    "outer",
                    json!({"kind": "section", "name": "Outer", "in": [{"doc": "contract"}]}),
                ),
                (
                    "keep",
                    json!({"kind": "section", "name": "Keep `markup`", "in": [{"doc": "contract"}, {"section": "Outer"}]}),
                ),
                (
                    "child",
                    json!({"kind": "section", "name": "Child *heading*", "in": [{"doc": "contract"}, {"section": "Outer"}, {"section": "Keep `markup`"}]}),
                ),
                (
                    "pattern",
                    json!({"kind": "section", "pattern": "^(Peer|Next)$", "in": [{"doc": "contract"}]}),
                ),
                (
                    "missing",
                    json!({"kind": "section", "name": "Inside a fence", "in": [{"doc": "contract"}]}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        for (name, spans) in [
            ("outer", vec![(1, 12)]),
            ("keep", vec![(2, 9)]),
            ("child", vec![(7, 9)]),
            ("pattern", vec![(10, 12), (13, 14)]),
        ] {
            check(&names, &[name]).unwrap();
            let hits = &names[name].selectors[0].matches;
            assert_eq!(
                hits.iter()
                    .map(|m| (m.start_line, m.end_line))
                    .collect::<Vec<_>>(),
                spans
            );
        }
        assert!(
            check(&names, &["missing"])
                .unwrap_err()
                .to_string()
                .contains("missing selector 0 (section): resolves to nothing")
        );
    }

    #[test]
    fn markdown_doc_stems_can_be_narrowed_by_crate_or_package() {
        let d = repo(&[
            ("a/Cargo.toml", "[package]\nname = 'first'\n"),
            ("a/README.md", "# Intro\n"),
            ("b/package.json", r#"{"name":"second"}"#),
            ("b/docs/README.md", "\n# Intro\n"),
        ]);
        let p = d.path();
        let file = registry(
            p,
            &[
                (
                    "ambiguous",
                    json!({"kind": "section", "name": "Intro", "in": [{"doc": "README"}]}),
                ),
                (
                    "crate",
                    json!({"kind": "section", "name": "Intro", "in": [{"crate": "first"}, {"doc": "README"}]}),
                ),
                (
                    "npm",
                    json!({"kind": "section", "name": "Intro", "in": [{"package": "second"}, {"doc": "README"}]}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        check(&names, &["crate", "npm"]).unwrap();
        assert_eq!(names["crate"].selectors[0].matches[0].file, "a/README.md");
        assert_eq!(
            names["npm"].selectors[0].matches[0].file,
            "b/docs/README.md"
        );
        let error = check(&names, &["ambiguous"]).unwrap_err().to_string();
        for expected in [
            "ambiguous selector 0",
            "a/README.md:1",
            "b/docs/README.md:2",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn markdown_rows_use_first_cell_text_and_items_include_continuations() {
        let doc = concat!(
            "# Guide\n",
            "## The route table\n",
            "| Route | Meaning |\n",
            "| --- | --- |\n",
            "| `/_clax/stripe/webhook` | Webhook |\n",
            "| **[payment](/other)** | `/_clax/stripe/webhook` |\n",
            "\n",
            "## Checks\n",
            "- `node test-payments.mjs`: payment checks\n",
            "  including a restart\n",
            "  - nested payment check\n",
            "- Other check\n",
        );
        let d = repo(&[("README.md", doc)]);
        let p = d.path();
        let file = registry(
            p,
            &[
                (
                    "webhook",
                    json!({"kind": "row", "name": "/_clax/stripe/webhook", "in": [{"doc": "README"}, {"section": "The route table"}]}),
                ),
                ("plain", json!({"kind": "row", "pattern": "^payment$"})),
                (
                    "checks",
                    json!({"kind": "item", "pattern": "test-payments|nested payment", "in": [{"doc": "README"}, {"section": "Checks"}]}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        check(&names, &["webhook", "plain", "checks"]).unwrap();
        for (name, first, last) in [("webhook", 5, 5), ("plain", 6, 6), ("checks", 9, 11)] {
            let hits = &names[name].selectors[0].matches;
            assert_eq!(hits.len(), 1);
            assert_eq!((hits[0].start_line, hits[0].end_line), (first, last));
        }
    }

    #[test]
    fn clax_pay_fixture_has_only_kind_selectors_and_keeps_the_pay_names() {
        let fixture = include_str!("../tests/fixtures/clax-pay-pathless.jsonl");
        let entries = jsonl_entries(fixture).unwrap();
        let old = tokens(include_str!("../tests/fixtures/clax-qualifier-names.json")).unwrap();
        let mut expected: BTreeSet<_> = old
            .into_iter()
            .map(|e| e.name)
            .filter(|n| n == "pay" || n.starts_with("pay."))
            .collect();
        // The current registry adds a pack-catalog token after the older snapshot.
        expected.insert("pay.pack-catalog".into());
        assert_eq!(entries.keys().cloned().collect::<BTreeSet<_>>(), expected);
        for entry in entries.values() {
            for selector in entry.value.iter().flatten() {
                assert!(selector.get("kind").is_some(), "{}: {selector}", entry.name);
                for key in [
                    "path", "line", "span", "sha", "quote", "exact", "prefix", "query",
                ] {
                    assert!(selector.get(key).is_none(), "{}: {selector}", entry.name);
                }
            }
        }
    }

    #[test]
    fn module_matches_its_whole_file_or_inline_body() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (
                "store/src/lib.rs",
                "#[cfg(test)]\npub mod orders;\nmod inline {\n    fn item() {}\n}\n",
            ),
            ("store/src/orders.rs", "\n//! Orders\nfn item() {}\n\n"),
            ("other/src/orders.rs", "fn other() {}\n"),
        ]);
        let p = d.path();
        let file = registry(
            p,
            &[
                (
                    "orders",
                    json!({"kind":"module","name":"orders","in":[{"crate":"store"}]}),
                ),
                (
                    "inline",
                    json!({"kind":"module","name":"inline","in":[{"crate":"store"}]}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        check(&names, &["orders", "inline"]).unwrap();
        assert_eq!(
            names["orders"].match_places().collect::<Vec<_>>(),
            [("store/src/lib.rs", 1, 2), ("store/src/orders.rs", 1, 4)]
        );
        assert_eq!(
            names["inline"].match_places().collect::<Vec<_>>(),
            [("store/src/lib.rs", 3, 5)]
        );
    }

    #[test]
    fn attachments_follow_rust_uses_and_leading_comments() {
        let src = concat!(
            "use a::Used as Alias;\n",
            "use a::Shared;\n",
            "use a::{Both, Outside};\n",
            "use a::{Inside, Unused};\n",
            "use a::{Inside, *};\n",
            "use a::b::{self, Inside};\n",
            "// disconnected\n",
            "\n",
            "/* directly\n",
            "   above */\n",
            "// still adjacent\n",
            "/// Documentation\n",
            "#[attribute(Alias)]\n",
            "fn picked() { Shared(); Both(); Inside(); b::call(); }\n",
            "fn other() { Shared(); Outside(); }\n",
        );
        let d = repo(&[("src/lib.rs", src)]);
        let file = registry(d.path(), &[("pick", json!({"kind":"fn","name":"picked"}))]);
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let matches = &names["pick"].selectors[0].matches;
        assert_eq!(
            matches
                .iter()
                .map(|m| (m.start_line, m.end_line, m.attached))
                .collect::<Vec<_>>(),
            [(1, 1, true), (6, 6, true), (9, 11, true), (12, 14, false)]
        );
        for (m, text) in matches.iter().zip([
            "use a::Used as Alias;",
            "use a::b::{self, Inside};",
            "/* directly\n   above */\n// still adjacent",
        ]) {
            assert_eq!(m.selector_index, 0);
            assert_eq!(m.name, "pick");
            assert_eq!(m.blob_sha, matches[3].blob_sha);
            assert_eq!(m.node_sha256, crate::pins::sha256(text));
            assert_eq!(json!(m)["attached"], true);
        }
        let ordinary = json!(&matches[3]);
        assert!(ordinary.get("attached").is_none());
        assert_eq!(
            serde_json::from_value::<Match>(ordinary).unwrap(),
            matches[3]
        );
    }

    #[test]
    fn attachments_follow_whole_script_imports_shared_by_a_name() {
        let script = concat!(
            "import { remote as local } from './a';\n",
            "import defaultValue, {\n   inside, otherExport\n} from './b';\n",
            "import { shared } from './c';\n",
            "import { missing } from './d';\n",
            "import './side-effect';\n",
            "export function picked() { local(); defaultValue(); inside(); shared(); }\n",
            "export const alsoPicked = () => otherExport();\n",
            "function other() { shared(); }\n",
        );
        let d = repo(&[("app.ts", script)]);
        let entries = jsonl_entries(r#"{"name":"pick","value":[{"kind":"fn","name":"alsoPicked"},{"kind":"fn","name":"picked"}]}"#).unwrap().into_values().collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let selectors = &names["pick"].selectors;
        assert_eq!(selectors[0].matches.len(), 1);
        assert_eq!(
            selectors[1]
                .matches
                .iter()
                .map(|m| (m.start_line, m.end_line, m.attached))
                .collect::<Vec<_>>(),
            [(1, 1, true), (2, 4, true), (8, 8, false)]
        );
    }

    #[test]
    fn data_attachments_follow_rust_test_literals() {
        let data = "{\n  \"x\": true\n}\n";
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (
                "store/tests/selected.rs",
                r#"
#[test]
fn selected() {
    include_str!("fixtures/x.json");
    include_bytes!("fixtures/y.json");
    include_str!("fixtures/guide.md");
    include!("fixtures/code.rs");
    read("fixtures/expected");
    read("fixtures/shared.json");
    read("fixtures/code.rs");
    // read("fixtures/ignored.json");
}
"#,
            ),
            ("store/tests/fixtures/x.json", data),
            ("store/tests/fixtures/y.json", "{}"),
            ("store/tests/fixtures/guide.md", "# Guide\n"),
            ("store/tests/fixtures/code.rs", "fn code() {}"),
            ("store/fixtures/expected/deep/one.snap", "snapshot"),
            ("store/fixtures/expected/two.jsonl", "{}"),
            ("store/fixtures/expected/code.rs", "fn code() {}"),
            ("store/fixtures/expected-extra/one.snap", "neighbor"),
            ("store/fixtures/shared.json", "{}"),
            ("store/fixtures/code.rs", "fn code() {}"),
            ("store/fixtures/ignored.json", "{}"),
            (
                "store/tests/other.rs",
                "#[test]\nfn other() { include_str!(\"../fixtures/shared.json\"); }",
            ),
            ("elsewhere/Cargo.toml", "[package]\nname = 'elsewhere'\n"),
            (
                "elsewhere/tests/other.rs",
                "#[test]\nfn other() { include_str!(\"../../store/tests/fixtures/x.json\"); }",
            ),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"test","name":"selected","in":[{"crate":"store"}]}]}"#,
        ).unwrap().into_values().collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let place = &names["pick"];
        let attached: Vec<_> = place.selectors[0]
            .matches
            .iter()
            .filter(|m| m.attached)
            .collect();
        assert_eq!(
            attached
                .iter()
                .map(|m| (m.file.as_str(), m.start_line, m.end_line))
                .collect::<Vec<_>>(),
            [
                ("store/fixtures/expected/deep/one.snap", 1, 1),
                ("store/fixtures/expected/two.jsonl", 1, 1),
                ("store/tests/fixtures/guide.md", 1, 1),
                ("store/tests/fixtures/x.json", 1, 3),
                ("store/tests/fixtures/y.json", 1, 1),
            ],
        );
        assert_eq!(attached[3].node_sha256, crate::pins::sha256(data));
        assert_eq!(place.notes, ["shared data: store/fixtures/shared.json"]);
    }

    #[test]
    fn data_attachments_follow_a_module_fixture_directory() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (
                "store/src/snapshots.rs",
                r#"fn fixture() { path(env!("CARGO_MANIFEST_DIR")).join("fixtures"); }"#,
            ),
            ("store/fixtures/output.json", "{}"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"module","name":"snapshots","in":[{"crate":"store"}]}]}"#,
        )
        .unwrap()
        .into_values()
        .collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let attached = &names["pick"].selectors[0].matches[0];
        assert_eq!(attached.file, "store/fixtures/output.json");
        assert!(attached.attached);
    }

    #[test]
    fn data_attachments_follow_a_sibling_crate_fixture_directory() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (
                "store/src/snapshots.rs",
                r#"fn fixture() { path(env!("CARGO_MANIFEST_DIR")).join("../other/fixtures"); }"#,
            ),
            ("other/fixtures/output.json", "{}"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"module","name":"snapshots","in":[{"crate":"store"}]}]}"#,
        )
        .unwrap()
        .into_values()
        .collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let attached = names["pick"].selectors[0]
            .matches
            .iter()
            .find(|m| m.attached)
            .unwrap();
        assert_eq!(attached.file, "other/fixtures/output.json");
    }

    #[test]
    fn data_follows_a_declared_test_module_that_joins_a_sibling_fixture_directory() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            ("store/src/lib.rs", "pub mod toolpath;\n"),
            ("store/src/toolpath/mod.rs", "pub fn seal() {}\n#[cfg(test)]\nmod tests;\n"),
            (
                "store/src/toolpath/tests.rs",
                "fn data(name: &str) -> PathBuf {\n    PathBuf::from(env!(\"CARGO_MANIFEST_DIR\"))\n        .join(\"../core/tests/toolpath\")\n        .join(name)\n}\n",
            ),
            ("core/Cargo.toml", "[package]\nname = 'core'\n"),
            ("core/tests/toolpath/expected/export.json", "{}"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"module","name":"tests","in":[{"crate":"store"},{"module":"toolpath"}]}]}"#,
        )
        .unwrap()
        .into_values()
        .collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let files: Vec<_> = names["pick"].selectors[0]
            .matches
            .iter()
            .map(|m| (m.file.as_str(), m.attached))
            .collect();
        assert!(
            files.contains(&("core/tests/toolpath/expected/export.json", true)),
            "{files:?} {:?}",
            names["pick"].notes
        );
    }

    #[test]
    fn data_follows_the_fn_a_test_reads_it_through() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (
                "store/src/golden.rs",
                "fn data(name: &str) -> PathBuf {\n    PathBuf::from(env!(\"CARGO_MANIFEST_DIR\")).join(\"golden\").join(name)\n}\n",
            ),
            ("store/golden/a.json", "{}"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"fn","name":"data","in":[{"crate":"store"}]}]}"#,
        )
        .unwrap()
        .into_values()
        .collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        assert!(names["pick"].selectors[0]
            .matches
            .iter()
            .any(|m| m.attached && m.file == "store/golden/a.json"));
    }

    #[test]
    fn data_naming_the_repo_or_a_whole_crate_never_attaches() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            (
                "store/src/snapshots.rs",
                r#"fn fixture() { let root = path(env!("CARGO_MANIFEST_DIR")); root.join(".."); root.join(""); root.join("../other"); }"#,
            ),
            ("store/fixtures/output.json", "{}"),
            ("other/Cargo.toml", "[package]\nname = 'other'\n"),
            ("other/fixtures/output.json", "{}"),
            ("README.json", "{}"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"module","name":"snapshots","in":[{"crate":"store"}]}]}"#,
        )
        .unwrap()
        .into_values()
        .collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        assert!(
            names["pick"].selectors[0].matches.iter().all(|m| !m.attached),
            "{:?}",
            names["pick"].selectors[0].matches
        );
    }

    #[test]
    fn a_broad_path_outside_the_match_does_not_share_its_data() {
        let d = repo(&[
            ("store/Cargo.toml", "[package]\nname = 'store'\n"),
            ("store/src/lib.rs", "mod snapshots;\nmod other;\n"),
            (
                "store/src/snapshots.rs",
                r#"fn fixture() { include_str!("../fixtures/output.json"); }"#,
            ),
            (
                "store/src/other.rs",
                r#"fn root() { let root = path(env!("CARGO_MANIFEST_DIR")); root.join(".."); root.join(""); }"#,
            ),
            ("store/fixtures/output.json", "{}"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"module","name":"snapshots","in":[{"crate":"store"}]}]}"#,
        )
        .unwrap()
        .into_values()
        .collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        assert_eq!(
            names["pick"].selectors[0]
                .matches
                .iter()
                .filter(|m| m.attached)
                .map(|m| m.file.as_str())
                .collect::<Vec<_>>(),
            // lib.rs is the `mod snapshots;` line, which follows its module.
            ["store/fixtures/output.json", "store/src/lib.rs"]
        );
    }

    #[test]
    fn data_attachments_follow_relative_script_reads() {
        let d = repo(&[
            ("web/package.json", r#"{"name":"web"}"#),
            (
                "web/tests/payment.test.ts",
                r#"
test("selected", async () => {
    readFile("./cases.json");
    await import("../more.json");
    await import("./helper.ts");
    readFile("./shared.json");
});
"#,
            ),
            ("web/tests/cases.json", "{}"),
            ("web/more.json", "{}"),
            ("web/tests/helper.ts", "export const x = 1;"),
            ("web/tests/shared.json", "{}"),
            ("web/other.ts", "import cases from './tests/shared.json';"),
        ]);
        let entries = jsonl_entries(
            r#"{"name":"pick","value":[{"kind":"test","name":"selected","in":[{"package":"web"}]}]}"#,
        ).unwrap().into_values().collect();
        let names = resolve_at_commit(entries, d.path(), "HEAD").unwrap();
        check(&names, &["pick"]).unwrap();
        let place = &names["pick"];
        assert_eq!(
            place.selectors[0]
                .matches
                .iter()
                .filter(|m| m.attached)
                .map(|m| m.file.as_str())
                .collect::<Vec<_>>(),
            ["web/more.json", "web/tests/cases.json"],
        );
        assert_eq!(place.notes, ["shared data: web/tests/shared.json"]);
    }

    #[test]
    fn attachments_follow_only_the_parent_of_a_module_file() {
        let d = repo(&[
            ("Cargo.toml", "[package]\nname = 'store'\n"),
            ("tests/integration.rs", "mod payments;\n"),
            ("tests/payments.rs", "fn example() {}\n"),
            (
                "src/lib.rs",
                "mod billing {\n  #[cfg(test)]\n  pub mod payments;\n}\n",
            ),
            ("src/billing/payments/mod.rs", "fn item() {}\n"),
            ("src/other.rs", "mod payments;\n"),
        ]);
        let file = registry(
            d.path(),
            &[
                (
                    "billing",
                    json!({"kind":"module","name":"payments","in":[{"module":"billing"}]}),
                ),
                (
                    "test",
                    json!({"kind":"module","name":"payments","expect":"some"}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        assert_eq!(
            names["billing"].match_places().collect::<Vec<_>>(),
            [("src/billing/payments/mod.rs", 1, 1), ("src/lib.rs", 2, 3)]
        );
        assert_eq!(
            names["test"].match_places().collect::<Vec<_>>(),
            [
                ("src/billing/payments/mod.rs", 1, 1),
                ("src/lib.rs", 2, 3),
                ("tests/integration.rs", 1, 1),
                ("tests/payments.rs", 1, 1),
            ]
        );
    }

    #[test]
    fn attachments_follow_a_module_declared_with_a_path_attribute() {
        let d = repo(&[
            ("src/billing.rs", "#[path = \"alternate/payments.rs\"]\nmod payments;\n"),
            ("src/alternate/payments.rs", "fn item() {}\n"),
            ("src/billing/payments.rs", "fn unrelated() {}\n"),
        ]);
        let file = registry(d.path(), &[
            ("actual", json!({"kind":"module","name":"payments","in":[{"module":"alternate"}]})),
            ("unrelated", json!({"kind":"module","name":"payments","in":[{"module":"billing"}]})),
        ]);
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        assert_eq!(
            names["actual"].match_places().collect::<Vec<_>>(),
            [("src/alternate/payments.rs", 1, 1), ("src/billing.rs", 1, 2)]
        );
        assert_eq!(
            names["unrelated"].match_places().collect::<Vec<_>>(),
            [("src/billing/payments.rs", 1, 1)]
        );
    }

    #[test]
    fn attachments_cut_imports_from_the_side_where_the_name_is_used() {
        let d = repo(&[
            ("src/lib.rs", "use a::old;\nfn picked() { old(); }\n"),
            (
                FILE,
                r#"{"pay":{"pick":{"$value":[{"kind":"fn","name":"picked"}]}}}"#,
            ),
        ]);
        let p = d.path();
        std::fs::write(
            p.join("src/lib.rs"),
            "use a::new;\nfn picked() { new(); }\n",
        )
        .unwrap();
        git(
            p,
            &[
                "-c",
                "user.name=Names test",
                "-c",
                "user.email=names@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qam",
                "replace import",
            ],
            &[],
            None,
        )
        .unwrap();

        let (base, wip) = resolve_for_cut(None, p, "HEAD^", "HEAD").unwrap();
        let units = crate::tree::units(p, "HEAD^", "HEAD").unwrap();
        let records = crate::qual::parse(
            r#"{"metabox":"1","type":"annotation","subject":"pay.pick","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"intent","body":{"kind":"intent","summary":"A symbol","tags":["quality:pick"]}}"#,
        );
        let (plan, report) = crate::plan::from_intents_with_base(
            &units,
            &records,
            "HEAD^",
            None,
            &[],
            &wip,
            &base,
            "HEAD",
        )
        .unwrap();
        let cut = crate::cut::Cut::parse(&plan).unwrap();
        assert!(cut.fridge.take.is_empty());
        assert_eq!(cut.matches["pick"], report.matches);
        assert_eq!(report.matches.len(), 2);
        assert!(report.matches[0].attached);
        assert_eq!(
            report.matches[0].node_sha256,
            crate::pins::sha256("use a::new;")
        );
    }

    #[test]
    fn script_module_matches_whole_files_by_stem_and_package() {
        let script = "\n// Module comment\nexport const value = 1;\n\n";
        let d = repo(&[
            ("worker/package.json", r#"{"name":"worker"}"#),
            ("worker/src/fake-stripe.mjs", script),
            (
                "worker/src/fake-stripe.test.mjs",
                "test('runs', () => {});\n",
            ),
            ("worker/src/common.cjs", "module.exports = {};\n"),
            ("other/package.json", r#"{"name":"other"}"#),
            ("other/fake-stripe.mjs", "export const other = 1;\n"),
        ]);
        let p = d.path();
        let file = registry(
            p,
            &["fake-stripe", "fake-stripe.test", "common"].map(|name| {
                (
                    name,
                    json!({"kind":"module","name":name,"in":[{"package":"worker"}]}),
                )
            }),
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        check(&names, &["fake-stripe", "fake-stripe.test", "common"]).unwrap();
        for (name, path, last) in [
            ("fake-stripe", "worker/src/fake-stripe.mjs", 4),
            ("fake-stripe.test", "worker/src/fake-stripe.test.mjs", 1),
            ("common", "worker/src/common.cjs", 1),
        ] {
            assert_eq!(
                names[name].match_places().collect::<Vec<_>>(),
                [(path, 1, last)]
            );
        }
        assert_eq!(
            names["fake-stripe"].selectors[0].matches[0].node_sha256,
            crate::pins::sha256(script)
        );
    }

    #[test]
    fn script_module_requires_one_match_when_requested() {
        let d = repo(&[
            ("package.json", r#"{"name":"worker"}"#),
            ("src/shared.mjs", "export const value = 1;\n"),
            ("tests/shared.cjs", "module.exports = {};\n"),
        ]);
        let p = d.path();
        let file = registry(
            p,
            &[
                (
                    "one",
                    json!({"kind":"module","name":"shared","in":[{"package":"worker"}],"expect":"one"}),
                ),
                (
                    "some",
                    json!({"kind":"module","name":"shared","in":[{"package":"worker"}],"expect":"some"}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        check(&names, &["some"]).unwrap();
        assert_eq!(names["some"].match_places().count(), 2);
        let error = check(&names, &["one"]).unwrap_err().to_string();
        assert!(error.contains("expected one match, found 2"), "{error}");
        assert!(error.contains("src/shared.mjs:1"), "{error}");
        assert!(error.contains("tests/shared.cjs:1"), "{error}");
    }

    #[test]
    fn a_kind_cuts_only_its_match_spans_at_base_and_wip() {
        let d = repo(&[
            ("a.rs", "fn picked() { old(); }\nfn other() { old(); }\n"),
            (FILE, r#"{"pay":{"pick":{"$value":[{"kind":"fn","name":"picked"}]}}}"#),
        ]);
        let p = d.path();
        let old = registry(p, &[("pay.pick", json!({"type":"file","path":"a.rs"}))]);
        let new = p.join("pathless.jsonl");
        std::fs::write(
            &new,
            r#"{"name":"pay.pick","value":[{"kind":"fn","name":"picked"}]}"#,
        )
        .unwrap();
        std::fs::write(
            p.join("a.rs"),
            "fn picked() { new(); }\nfn other() { new(); }\n",
        )
        .unwrap();
        git(
            p,
            &[
                "-c",
                "user.name=Names test",
                "-c",
                "user.email=names@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qam",
                "edit both functions",
            ],
            &[],
            None,
        )
        .unwrap();

        let diff = compare(p, &old, &new, "HEAD^", "HEAD", "pay.").unwrap();
        assert_eq!(
            diff["pay.pick"],
            (vec!["a.rs:-2".into(), "a.rs:+2".into()], vec![])
        );
        let same = compare(p, &new, &new, "HEAD^", "HEAD", "pay.").unwrap();
        assert_eq!(same["pay.pick"], (vec![], vec![]));
        assert!(
            compare(p, &old, &new, "HEAD^", "HEAD", "other.")
                .unwrap()
                .is_empty()
        );

        let units = crate::tree::units(p, "HEAD^", "HEAD").unwrap();
        let (base, wip) = resolve_for_cut(None, p, "HEAD^", "HEAD").unwrap();
        let records = crate::qual::parse(
            r#"{"metabox":"1","type":"annotation","subject":"pay.pick","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"intent","body":{"kind":"intent","summary":"A symbol","tags":["quality:pick"]}}"#,
        );
        let (plan, report) = crate::plan::from_intents_with_base(
            &units,
            &records,
            "HEAD^",
            None,
            &[],
            &wip,
            &base,
            "HEAD",
        )
        .unwrap();
        let cut = crate::cut::Cut::parse(&plan).unwrap();
        assert_eq!(report.matches.len(), 1);
        assert_eq!(cut.slices[0].take, ["a.rs:-1", "a.rs:+1"]);
        assert_eq!(cut.fridge.take, ["a.rs:-2", "a.rs:+2"]);
        let owned = crate::resolve::resolve(&units, &cut).unwrap();
        assert_eq!(owned.split(0).unwrap(), ["pick", "fridge", "pick", "fridge"]);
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
    fn a_migration_with_sqlite_triggers_reads_each_trigger_as_one_statement() {
        // The shape of clax's payment migrations: `WHEN ... IS NOT <expr>` and
        // `BEGIN SELECT RAISE(ABORT, '...'); END;`, which sqlparser does not read.
        let rust = concat!(
            "pub const MIGRATIONS: &[&str] = &[\n",
            "    \"CREATE TABLE payment_events (\n",
            "        provider TEXT NOT NULL CHECK (provider <> ''),\n",
            "        event_id TEXT NOT NULL CHECK (event_id <> ''),\n",
            "        PRIMARY KEY (provider, event_id)\n",
            "    ) WITHOUT ROWID;\n",
            "    CREATE TRIGGER payment_events_once BEFORE INSERT ON payment_events\n",
            "    WHEN EXISTS (SELECT 1 FROM payment_events\n",
            "        WHERE provider = NEW.provider AND event_id = NEW.event_id)\n",
            "    BEGIN SELECT RAISE(ABORT, 'a payment event is recorded once'); END;\n",
            "    CREATE TRIGGER payment_events_fixed BEFORE UPDATE ON payment_events\n",
            "    WHEN NEW.provider IS NOT OLD.provider\n",
            "        OR (OLD.event_id = 'x' AND NEW.event_id IS NOT 'x')\n",
            "    BEGIN SELECT RAISE(ABORT, 'a payment event''s row is not changed'); END;\n",
            "    CREATE TEMP TRIGGER payment_events_case AFTER INSERT ON payment_events\n",
            "    WHEN CASE WHEN NEW.provider = 'a' THEN 1 ELSE 0 END\n",
            "    BEGIN UPDATE payment_events SET provider = CASE WHEN provider = '' THEN 'x' ELSE provider END; END;\n",
            "    CREATE TABLE pack_catalogs (version INTEGER PRIMARY KEY);\",\n",
            "];\n",
        );
        let path = "store/src/migrations.rs";
        let d = repo(&[(path, rust)]);
        let file = registry(
            d.path(),
            &[
                (
                    "events",
                    json!({"kind": "migration", "creates": "payment_events"}),
                ),
                (
                    "catalogs",
                    json!({"kind": "migration", "creates": "pack_catalogs"}),
                ),
                ("table", json!({"kind": "table", "name": "pack_catalogs"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        for (name, start, last) in [("events", 2, 18), ("catalogs", 2, 18), ("table", 18, 18)] {
            check(&names, &[name]).unwrap();
            let hits = &names[name].selectors[0].matches;
            assert_eq!(hits.len(), 1, "{name}");
            assert_eq!(
                (hits[0].file.as_str(), hits[0].start_line, hits[0].end_line),
                (path, start, last),
                "{name}"
            );
        }
        assert_eq!(
            names["table"].selectors[0].matches[0].node_sha256,
            crate::pins::sha256("CREATE TABLE pack_catalogs (version INTEGER PRIMARY KEY);")
        );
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
    fn script_names_pin_functions_components_and_test_statements() {
        let export = "export const shared = () => 1;";
        let script = format!(
            "{export}\nclass Client {{ send() {{}} }}\nconst ordinary = function () {{}};\n"
        );
        let test = r#"test('can\x20ship', () => {});"#;
        let tsx = concat!(
            "export function Panel() {\n",
            "  function helper() {}\n",
            "  return (<><div /></>);\n",
            "}\n",
            "export const Badge = () => <strong />;\n",
            "function Ordinary() { const callback = () => <b />; return 1; }\n",
        );
        let d = repo(&[
            ("a/package.json", r#"{"name":"@scope/first"}"#),
            ("b/package.json", r#"{"name":"second"}"#),
            ("a/src/app.ts", &script),
            ("b/src/app.mts", "function shared() {}\n"),
            ("a/src/main.js", "export function start() {}\n"),
            ("a/src/app.test.mjs", &format!("// case\n{test}\n")),
            (
                "a/src/app.test.ts",
                "describe(\"suite\", () => {\n  it(\"runs\", () => {});\n});\n",
            ),
            ("a/src/view.tsx", tsx),
        ]);
        let p = d.path();
        std::fs::write(p.join("a/package.json"), r#"{"name":"dirty"}"#).unwrap();
        let file = registry(
            p,
            &[
                (
                    "scoped",
                    json!({"kind":"fn","name":"shared","in":[{"package":"@scope/first"}]}),
                ),
                ("method", json!({"kind":"fn","name":"send"})),
                ("expression", json!({"kind":"fn","name":"ordinary"})),
                ("js", json!({"kind":"fn","name":"start"})),
                ("js-test", json!({"kind":"test","name":"can ship"})),
                ("ts-test", json!({"kind":"test","pattern":"^runs$"})),
                ("suite", json!({"kind":"test","name":"suite"})),
                ("tsx", json!({"kind":"component","name":"Panel"})),
                ("arrow", json!({"kind":"component","name":"Badge"})),
                (
                    "nested",
                    json!({"kind":"fn","name":"helper","in":[{"package":"@scope/first"},{"component":"Panel"}]}),
                ),
                (
                    "nested-fn",
                    json!({"kind":"fn","name":"helper","in":[{"fn":"Panel"}]}),
                ),
                ("ambiguous", json!({"kind":"fn","name":"shared"})),
                ("not-jsx", json!({"kind":"component","name":"Ordinary"})),
            ],
        );
        let names = resolve_at(Some(&file), p, "HEAD").unwrap();
        for (name, file, first, last) in [
            ("scoped", "a/src/app.ts", 1, 1),
            ("method", "a/src/app.ts", 2, 2),
            ("expression", "a/src/app.ts", 3, 3),
            ("js", "a/src/main.js", 1, 1),
            ("js-test", "a/src/app.test.mjs", 2, 2),
            ("ts-test", "a/src/app.test.ts", 2, 2),
            ("suite", "a/src/app.test.ts", 1, 3),
            ("tsx", "a/src/view.tsx", 1, 4),
            ("arrow", "a/src/view.tsx", 5, 5),
            ("nested", "a/src/view.tsx", 2, 2),
            ("nested-fn", "a/src/view.tsx", 2, 2),
        ] {
            check(&names, &[name]).unwrap();
            let m = names[name].selectors[0]
                .matches
                .iter()
                .find(|m| !m.attached)
                .unwrap();
            assert_eq!(
                (m.file.as_str(), m.start_line, m.end_line),
                (file, first, last),
                "{name}"
            );
        }
        assert_eq!(
            names["scoped"].selectors[0].matches[0].node_sha256,
            crate::pins::sha256(export)
        );
        assert_eq!(
            names["js-test"].selectors[0].matches[1].node_sha256,
            crate::pins::sha256(test)
        );
        let error = check(&names, &["ambiguous", "not-jsx"])
            .unwrap_err()
            .to_string();
        for expected in [
            "expected one match, found 2",
            "a/src/app.ts:1",
            "b/src/app.mts:1",
            "not-jsx selector 0 (component): resolves to nothing",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn whole_file_names_use_svelte_stems_and_top_level_workflow_names() {
        let svelte = "<script lang=\"ts\">let count: number = 1;</script>\n<h1>{count}</h1>\n";
        let workflow = "name: 'ci'\non: push\njobs:\n  build:\n    name: nested\n";
        let d = repo(&[
            ("web/package.json", r#"{"name":"web"}"#),
            ("web/view/AppSettings.svelte", svelte),
            (".github/workflows/build.yml", workflow),
            (".github/workflows/nested/ignore.yml", "name: ci\n"),
            (".github/other.yml", "name: ci\n"),
            ("invalid/Broken.svelte", "<div>{#if broken}\n"),
        ]);
        let file = registry(
            d.path(),
            &[
                (
                    "app",
                    json!({"kind":"component","name":"AppSettings","in":[{"package":"web"}]}),
                ),
                ("ci", json!({"kind":"workflow","name":"ci"})),
                ("nested", json!({"kind":"workflow","name":"nested"})),
                ("broken", json!({"kind":"component","name":"Broken"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        check(&names, &["app", "ci"]).unwrap();
        for (name, path, text, last) in [
            ("app", "web/view/AppSettings.svelte", svelte, 2),
            ("ci", ".github/workflows/build.yml", workflow, 5),
        ] {
            let m = &names[name].selectors[0].matches[0];
            assert_eq!((m.file.as_str(), m.start_line, m.end_line), (path, 1, last));
            assert_eq!(m.node_sha256, crate::pins::sha256(text));
        }
        let error = check(&names, &["nested", "broken"])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("nested selector 0 (workflow): resolves to nothing"),
            "{error}"
        );
        assert!(
            error.contains("invalid/Broken.svelte: Svelte does not parse cleanly"),
            "{error}"
        );
    }

    #[test]
    fn axum_routes_pin_the_call_and_a_same_crate_handler() {
        let d = repo(&[
            ("server/Cargo.toml", "[package]\nname = 'server'\n"),
            (
                "server/src/routes.rs",
                concat!(
                    "fn router() {\n",
                    "    Router::new()\n",
                    "        .route(\"/api/boom\", axum::routing::get(boom));\n",
                    "    // The other route.\n",
                    "    Router::new().route(r\"/api/other\", post(closure::handler));\n",
                    "    Router::new().route(\"/api/second\", get(boom));\n",
                    "}\n",
                ),
            ),
            ("server/src/handlers.rs", "pub async fn boom() {}\n"),
            ("other/Cargo.toml", "[package]\nname = 'other'\n"),
            ("other/src/lib.rs", "fn boom() {}\n"),
        ]);
        let file = registry(
            d.path(),
            &[
                (
                    "boom",
                    json!({"kind":"route","method":"get","route":"/api/boom"}),
                ),
                (
                    "other",
                    json!({"kind":"route","method":"post","pattern":"^/api/other$"}),
                ),
                (
                    "second",
                    json!({"kind":"route","method":"get","route":"/api/second"}),
                ),
                (
                    "both",
                    json!({"kind":"route","method":"get","pattern":"^/api/","expect":"one"}),
                ),
                (
                    "wrong-method",
                    json!({"kind":"route","method":"delete","route":"/api/boom"}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        for name in ["boom", "other", "second"] {
            check(&names, &[name]).unwrap();
        }
        let spans = |name: &str| {
            names[name].selectors[0]
                .matches
                .iter()
                .map(|m| (m.file.as_str(), m.start_line, m.end_line))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            spans("boom"),
            [
                ("server/src/handlers.rs", 1, 1),
                ("server/src/routes.rs", 2, 3)
            ]
        );
        assert_eq!(
            spans("other"),
            [
                ("server/src/routes.rs", 4, 4),
                ("server/src/routes.rs", 5, 5)
            ]
        );
        assert!(names["other"].selectors[0].matches[0].attached);
        assert_eq!(
            spans("second"),
            [
                ("server/src/handlers.rs", 1, 1),
                ("server/src/routes.rs", 6, 6)
            ]
        );
        let error = check(&names, &["both", "wrong-method"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("expected one match, found 2"), "{error}");
        assert!(
            error.contains("wrong-method selector 0 (route): resolves to nothing"),
            "{error}"
        );
    }

    #[test]
    fn chained_routes_each_own_only_their_own_route_call() {
        let d = repo(&[
            ("server/Cargo.toml", "[package]\nname = 'server'\n"),
            (
                "server/src/routes.rs",
                concat!(
                    "fn router() {\n",
                    "    Router::new()\n",
                    "        .route(\"/api/admin/payments\", get(payments))\n",
                    "        .route(\"/api/admin/packs\", get(packs))\n",
                    "        // Publishing a draft.\n",
                    "        .route(\"/api/admin/packs/publish\", get(publish))\n",
                    "}\n",
                ),
            ),
            (
                "server/src/handlers.rs",
                "pub async fn payments() {}\npub async fn packs() {}\npub async fn publish() {}\n",
            ),
        ]);
        let file = registry(
            d.path(),
            &[
                (
                    "payments",
                    json!({"kind":"route","method":"get","route":"/api/admin/payments"}),
                ),
                (
                    "packs",
                    json!({"kind":"route","method":"get","pattern":"^/api/admin/packs"}),
                ),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        // Before, the last route's span was the whole chain from `Router::new()`, so the
        // two names overlapped.
        check(&names, &["payments", "packs"]).unwrap();
        let routes = |name: &str| {
            names[name].selectors[0]
                .matches
                .iter()
                .filter(|m| m.file == "server/src/routes.rs")
                .map(|m| (m.start_line, m.end_line))
                .collect::<Vec<_>>()
        };
        // the first route keeps its receiver, `Router::new()` on line 2
        assert_eq!(routes("payments"), [(2, 3)]);
        let packs = routes("packs");
        assert!(packs.contains(&(4, 4)), "{packs:?}");
        assert!(packs.iter().all(|&(first, _)| first >= 4), "{packs:?}");
        assert!(packs.iter().any(|&(_, last)| last == 6), "{packs:?}");
    }

    #[test]
    fn rust_freeze_refuses_an_unclean_candidate_even_with_a_match() {
        // the broken file names `valid`, so a match could hide in it
        let d = repo(&[("bad.rs", "fn valid(\n"), ("good.rs", "fn valid() {}\n")]);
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
    fn script_names_pin_consts_classes_and_methods_by_class() {
        let admin = concat!(
            "const ALEX = person({ name: \"Alex\" });\n",
            "const MIA = person({\n",
            "  name: \"Mia\",\n",
            "});\n",
            "let draft = 1;\n",
            "describe(\"Admin\", () => {\n",
            "  it(\"lists\", () => {});\n",
            "});\n",
        );
        let screens = concat!(
            "export const SCREENS = [\n",
            "  { id: \"usage\" },\n",
            "];\n",
            "export const screensFor = () => SCREENS;\n",
        );
        let api = concat!(
            "export class RunActive extends Error {}\n",
            "\n",
            "export class ConfirmLargeChange extends Error {\n",
            "  constructor(public changes: string[]) {\n",
            "    super(\"large\");\n",
            "  }\n",
            "}\n",
        );
        let send = concat!(
            "class BotView {\n",
            "  me = \"\";\n",
            "  list(aid: string): void {\n",
            "    this.me = aid;\n",
            "  }\n",
            "}\n",
            "class QuestionsView {\n",
            "  list(qs: string[]): void {}\n",
            "}\n",
        );
        let d = repo(&[
            ("web/admin.test.ts", admin),
            ("web/screens.ts", screens),
            ("web/api.ts", api),
            ("web/send.svelte.ts", send),
        ]);
        let file = registry(
            d.path(),
            &[
                ("fixture", json!({"kind":"const","name":"MIA"})),
                ("array", json!({"kind":"const","name":"SCREENS"})),
                ("class", json!({"kind":"class","name":"ConfirmLargeChange"})),
                ("view", json!({"kind":"class","name":"BotView"})),
                (
                    "method",
                    json!({"kind":"fn","name":"list","in":[{"class":"BotView"}]}),
                ),
                ("unscoped", json!({"kind":"fn","name":"list"})),
                ("let", json!({"kind":"const","name":"draft"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        for (name, file, first, last) in [
            ("fixture", "web/admin.test.ts", 2, 4),
            ("array", "web/screens.ts", 1, 3),
            ("class", "web/api.ts", 3, 7),
            ("view", "web/send.svelte.ts", 1, 6),
            ("method", "web/send.svelte.ts", 3, 5),
        ] {
            check(&names, &[name]).unwrap();
            let m = names[name].selectors[0]
                .matches
                .iter()
                .find(|m| !m.attached)
                .unwrap();
            assert_eq!(
                (m.file.as_str(), m.start_line, m.end_line),
                (file, first, last),
                "{name}"
            );
        }
        // a method name two classes share needs its class; a `let` is not a constant
        let error = check(&names, &["unscoped"]).unwrap_err().to_string();
        assert!(error.contains("expected one match, found 2"), "{error}");
        let error = check(&names, &["let"]).unwrap_err().to_string();
        assert!(error.contains("resolves to nothing (0 matches)"), "{error}");
    }

    #[test]
    fn script_names_pin_type_aliases_and_interfaces_apart_from_values() {
        let settings = concat!(
            "export type Ctx = {\n",
            "  sells?: boolean;\n",
            "};\n",
            "export interface Screen {\n",
            "  step?: boolean;\n",
            "}\n",
            "export const Ctx = 1;\n",
        );
        let d = repo(&[("web/settings.ts", settings)]);
        let file = registry(
            d.path(),
            &[
                ("ctx", json!({"kind":"type","name":"Ctx"})),
                ("screen", json!({"kind":"interface","name":"Screen"})),
                ("value", json!({"kind":"const","name":"Ctx"})),
                ("wrong", json!({"kind":"type","name":"Screen"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        for (name, first, last) in [("ctx", 1, 3), ("screen", 4, 6), ("value", 7, 7)] {
            check(&names, &[name]).unwrap();
            let m = names[name].selectors[0]
                .matches
                .iter()
                .find(|m| !m.attached)
                .unwrap();
            assert_eq!(
                (m.file.as_str(), m.start_line, m.end_line),
                ("web/settings.ts", first, last),
                "{name}"
            );
        }
        // a type selector does not read an interface
        let error = check(&names, &["wrong"]).unwrap_err().to_string();
        assert!(error.contains("resolves to nothing (0 matches)"), "{error}");
    }

    #[test]
    fn an_unclean_file_that_never_names_the_selector_does_not_refuse_it() {
        let d = repo(&[
            ("web/bridge.ts", "const using = new Set<number>();\nfn( {\n"),
            ("web/pay.ts", "export function buyPack() {}\n"),
            ("bad.rs", "fn broken(\n"),
            ("good.rs", "fn valid() {}\n"),
        ]);
        let file = registry(
            d.path(),
            &[
                ("buy", json!({"kind": "fn", "name": "buyPack"})),
                ("valid", json!({"kind": "fn", "name": "valid"})),
                ("using", json!({"kind": "fn", "name": "using"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        check(&names, &["buy", "valid"]).unwrap();
        let error = check(&names, &["using"]).unwrap_err().to_string();
        assert!(
            error.contains("web/bridge.ts: typescript does not parse cleanly"),
            "{error}"
        );
    }

    #[test]
    fn only_a_verbatim_identifier_name_skips_files_that_lack_it() {
        let text = |sel: Value| KindSelector::read(&sel).unwrap().name_in_text().map(str::to_owned);
        for (kind, name) in [
            ("fn", "start"),
            ("struct", "Order"),
            ("enum", "Kind"),
            ("trait", "Pay"),
            ("const", "LIMIT"),
            ("impl", "Order"),
        ] {
            assert_eq!(
                text(json!({"kind": kind, "name": name})).as_deref(),
                Some(name),
                "{kind}"
            );
        }
        // a test title, a pattern, and the kinds found by path or their own spelling
        assert_eq!(text(json!({"kind": "test", "name": "can ship"})), None);
        assert_eq!(text(json!({"kind": "fn", "pattern": "^start$"})), None);
        assert_eq!(text(json!({"kind": "module", "name": "orders"})), None);
        assert_eq!(text(json!({"kind": "component", "name": "Panel"})), None);
        assert_eq!(text(json!({"kind": "workflow", "name": "ci"})), None);
        assert_eq!(text(json!({"kind": "section", "name": "Pay"})), None);
        assert_eq!(
            text(json!({"kind": "route", "method": "get", "route": "/pay"})),
            None
        );
    }

    #[test]
    fn an_exempt_selector_skips_an_unclean_script_and_names_it() {
        let d = repo(&[
            ("web/broken.ts", "const a = 1;\nconst b = 2;\nconst c = (;\n"),
            ("web/ok.test.ts", "test('can\\x20ship', () => {});\n"),
            ("good.rs", "fn valid() {}\n"),
        ]);
        let file = registry(
            d.path(),
            &[
                ("title", json!({"kind": "test", "name": "can ship"})),
                ("pattern", json!({"kind": "fn", "pattern": "^valid$"})),
                ("lost", json!({"kind": "test", "name": "never written"})),
            ],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        // the test title is spelled with an escape: the file is still read and matched
        assert_eq!(names["title"].selectors[0].matches.len(), 1);
        // a clean file matches; the unclean one is not read, and is named with its first error
        for exempt in ["title", "pattern"] {
            check(&names, &[exempt]).unwrap();
            let skipped = &names[exempt].selectors[0].skipped_unclean;
            assert_eq!(skipped.len(), 1, "{exempt}: {skipped:?}");
            assert!(skipped[0].starts_with("web/broken.ts:"), "{exempt}: {skipped:?}");
        }
        // with only the unclean file left, the selector still refuses, naming what it skipped
        let error = check(&names, &["lost"]).unwrap_err().to_string();
        assert!(
            error.contains("resolves to nothing (0 matches); skipped unclean: web/broken.ts:"),
            "{error}"
        );
    }

    #[test]
    fn an_exempt_selector_still_refuses_over_unclean_rust() {
        let d = repo(&[("good.rs", "fn valid() {}\n"), ("bad.rs", "fn broken(\n")]);
        let file = registry(
            d.path(),
            &[("pattern", json!({"kind": "fn", "pattern": "^valid$"}))],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        let error = check(&names, &["pattern"]).unwrap_err().to_string();
        assert!(error.contains("bad.rs: rust does not parse cleanly"), "{error}");
        assert!(names["pattern"].selectors[0].skipped_unclean.is_empty());
    }

    #[test]
    fn the_derived_plan_names_the_scripts_a_test_selector_skipped() {
        let d = repo(&[
            ("web/pay.test.ts", "describe(\"buys credits\", () => {});\n"),
            ("web/broken.test.ts", "describe(\"buys credits\", () => { (; });\n"),
        ]);
        let records = crate::qual::parse(
            r#"{"metabox":"1","type":"annotation","subject":"buys","issuer":"seat:t","created_at":"2026-12-02T00:00:00Z","id":"intent","body":{"kind":"intent","summary":"Buys","tags":["quality:buys"]}}"#,
        );
        let file = registry(
            d.path(),
            &[("buys", json!({"kind": "test", "name": "buys credits"}))],
        );
        let names = resolve_at(Some(&file), d.path(), "HEAD").unwrap();
        let (plan, report) =
            crate::plan::from_intents(&[], &records, "main", None, &[], &names, "HEAD").unwrap();
        assert_eq!(report.matches.len(), 1, "{plan}");
        assert_eq!(report.matches[0].file, "web/pay.test.ts");
        assert!(plan.contains("# buys: skipped unclean web/broken.test.ts:1\n"), "{plan}");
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
