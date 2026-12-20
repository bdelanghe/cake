//! Named selectors (docs/selectors.md, build step 2): `cake/selectors/<name>.toml`, one selector a
//! file, which a slice names in `selects` beside its `take`. A selector's `[[find]]`s (ORed)
//! resolve to spans: line ranges on the wip, where its added lines are, and on the base, where its
//! removed lines were (`side`). Its selection is the base..wip changed lines inside those spans,
//! and a slice owns them as it owns a line selector's ([`crate::resolve`]).
//!
//! The one engine so far is tree-sitter: ast-grep-core parses each file with the find's grammar,
//! and the find's query (a tree-sitter S-expression) names the nodes, `@item`, whose lines are the
//! spans. cake.lock records each resolution ([`Record`]); one whose inputs did not change is reused.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use ast_grep_core::matcher::{Pattern, PatternBuilder, PatternError};
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc, TSLanguage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tree_sitter::StreamingIterator;

use crate::cut::Cut;
use crate::diff::{Line, Unit, lines};
use crate::lock::Lock;
use crate::resolve::{glob, line_selector, line_selectors};
use crate::tree::{TextFile, git};

/// Where selector files are, under the repository's top directory.
pub const DIR: &str = "cake/selectors";

/// The engine built so far.
pub const ENGINE: &str = "tree-sitter";

/// The engines docs/selectors.md names that are not built yet.
const LATER: &[&str] = &["path", "text", "native", "symbol", "rewrite"];

/// The crates the tree-sitter engine runs on, at the versions Cargo.lock locks (a test holds this
/// to Cargo.lock). A resolution records the ones it used, so a grammar upgrade re-resolves.
pub const VERSIONS: &[(&str, &str)] = &[
    ("ast-grep-core", "0.51.3"),
    ("tree-sitter", "0.27.2"),
    ("tree-sitter-md", "0.5.4"),
    ("tree-sitter-nix", "0.3.0"),
    ("tree-sitter-python", "0.25.0"),
    ("tree-sitter-rust", "0.24.2"),
    ("tree-sitter-svelte-ng", "1.0.2"),
    ("tree-sitter-toml-ng", "0.7.0"),
    ("tree-sitter-typescript", "0.23.2"),
];

/// The selector directory of the repository `repo` is in: [`DIR`] under its top directory.
pub fn dir(repo: &Path) -> PathBuf {
    git(repo, &["rev-parse", "--show-toplevel"], &[], None)
        .ok()
        .and_then(|t| crate::git_guard::one_path(&t).ok().map(PathBuf::from))
        .unwrap_or_else(|| repo.to_path_buf())
        .join(DIR)
}

/// A language a tree-sitter find parses; its grammar is compiled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    Python,
    Nix,
    Markdown,
    Toml,
}

impl Lang {
    pub const ALL: [Lang; 7] = [
        Lang::Rust,
        Lang::TypeScript,
        Lang::Tsx,
        Lang::Python,
        Lang::Nix,
        Lang::Markdown,
        Lang::Toml,
    ];

    /// Its name in a find's `lang`.
    pub fn name(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::Python => "python",
            Lang::Nix => "nix",
            Lang::Markdown => "markdown",
            Lang::Toml => "toml",
        }
    }

    pub fn parse(name: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.name() == name)
    }

    /// The extensions of the files a find in this language reads.
    fn extensions(self) -> &'static [&'static str] {
        match self {
            Lang::Rust => &["rs"],
            Lang::TypeScript => &["ts", "mts", "cts"],
            Lang::Tsx => &["tsx"],
            Lang::Python => &["py", "pyi"],
            Lang::Nix => &["nix"],
            Lang::Markdown => &["md", "markdown"],
            Lang::Toml => &["toml"],
        }
    }

    /// Whether a find in this language reads the file at `path` (by its extension).
    pub fn has(self, path: &str) -> bool {
        let file = path.rsplit('/').next().unwrap_or(path);
        file.rsplit_once('.')
            .is_some_and(|(_, ext)| self.extensions().contains(&ext))
    }

    /// The language of the file at `path`, by its extension.
    pub fn of(path: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.has(path))
    }

    /// The tags query (tree-sitter `tags.scm`) its grammar crate ships: Rust, Python and
    /// TypeScript do; the Nix, Markdown and TOML crates ship none.
    pub fn tags(self) -> Option<&'static str> {
        match self {
            Lang::Rust => Some(tree_sitter_rust::TAGS_QUERY),
            Lang::Python => Some(tree_sitter_python::TAGS_QUERY),
            Lang::TypeScript | Lang::Tsx => Some(tree_sitter_typescript::TAGS_QUERY),
            Lang::Nix | Lang::Markdown | Lang::Toml => None,
        }
    }

    /// `<grammar crate>@<version>`, as a qualifier names registry's selector pins its grammar
    /// (`tree-sitter-rust@0.24.2`).
    pub fn grammar_at(self) -> String {
        let v = VERSIONS
            .iter()
            .find(|(c, _)| *c == self.grammar())
            .map_or("", |(_, v)| v);
        format!("{}@{v}", self.grammar())
    }

    /// Its grammar crate, as [`VERSIONS`] names it.
    fn grammar(self) -> &'static str {
        match self {
            Lang::Rust => "tree-sitter-rust",
            Lang::TypeScript | Lang::Tsx => "tree-sitter-typescript",
            Lang::Python => "tree-sitter-python",
            Lang::Nix => "tree-sitter-nix",
            Lang::Markdown => "tree-sitter-md",
            Lang::Toml => "tree-sitter-toml-ng",
        }
    }
}

impl ast_grep_core::Language for Lang {
    fn kind_to_id(&self, kind: &str) -> u16 {
        self.get_ts_language().id_for_node_kind(kind, true)
    }
    fn field_to_id(&self, field: &str) -> Option<u16> {
        self.get_ts_language()
            .field_id_for_name(field)
            .map(|f| f.get())
    }
    fn build_pattern(
        &self,
        builder: &PatternBuilder,
    ) -> std::result::Result<Pattern, PatternError> {
        builder.build(|src| StrDoc::try_new(src, *self))
    }
}

impl LanguageExt for Lang {
    fn get_ts_language(&self) -> TSLanguage {
        match self {
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
            Lang::Nix => tree_sitter_nix::LANGUAGE.into(),
            // the block grammar: sections, headings, paragraphs, lists, code blocks
            Lang::Markdown => tree_sitter_md::LANGUAGE.into(),
            Lang::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        }
    }
}

/// Which tree a selector's spans are on: the wip (`after`: its added lines), the base (`before`:
/// its removed lines), or both (the default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    After,
    Before,
    #[default]
    Both,
}

impl Side {
    pub fn name(self) -> &'static str {
        match self {
            Side::After => "after",
            Side::Before => "before",
            Side::Both => "both",
        }
    }

    /// Whether spans are found on the wip (`after`) or on the base.
    fn has(self, after: bool) -> bool {
        self == Side::Both || (self == Side::After) == after
    }
}

/// One `[[find]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Find {
    pub engine: String,
    pub lang: Lang,
    pub query: String,
    /// Globs (`*`, `**`) on the file's path; empty: every file of the language the diff changes.
    pub paths: Vec<String>,
}

/// A selector file, parsed and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub name: String,
    /// The qualifier record (origin id) this selector must find code for.
    pub record: String,
    pub side: Side,
    pub finds: Vec<Find>,
    /// `[witness] run`: read, not run (witnesses are build step 4).
    pub witness: Option<String>,
    /// sha256 of the file's text.
    pub file_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectorFile {
    name: String,
    record: String,
    #[serde(default)]
    side: Side,
    #[serde(default)]
    find: Vec<FindFile>,
    witness: Option<WitnessFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindFile {
    engine: String,
    lang: String,
    query: String,
    paths: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WitnessFile {
    run: String,
}

impl Selector {
    /// A selector file's text; `stem` is the file's name without `.toml`, which `name` must be.
    pub fn parse(stem: &str, text: &str) -> Result<Selector> {
        let f: SelectorFile = toml::from_str(text)
            .with_context(|| format!("selector {stem}: not a selector file"))?;
        if f.name != stem {
            bail!(
                "selector {stem}: name {:?} is not its file's name ({stem}.toml)",
                f.name
            );
        }
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if f.record.len() != 64 || !f.record.bytes().all(hex) {
            bail!(
                "selector {stem}: record {:?} is not a qualifier origin id (64 lowercase hex digits)",
                f.record
            );
        }
        if f.find.is_empty() {
            bail!("selector {stem}: no [[find]]; a selector needs at least one (they are ORed)");
        }
        let mut finds = vec![];
        for (i, x) in f.find.into_iter().enumerate() {
            let at = format!("selector {stem}: find {}", i + 1);
            if x.engine != ENGINE {
                if LATER.contains(&x.engine.as_str()) {
                    bail!(
                        "{at}: engine {:?} is not built yet; only {ENGINE} is",
                        x.engine
                    );
                }
                bail!(
                    "{at}: unknown engine {:?}; {ENGINE} is built, {} are not yet",
                    x.engine,
                    LATER.join(", ")
                );
            }
            let lang = Lang::parse(&x.lang).ok_or_else(|| {
                anyhow!(
                    "{at}: unknown lang {:?}; one of {}",
                    x.lang,
                    Lang::ALL.map(Lang::name).join(", ")
                )
            })?;
            let paths = match x.paths {
                None => vec![],
                Some(toml::Value::String(g)) => vec![g],
                Some(toml::Value::Array(gs)) => gs
                    .into_iter()
                    .map(|g| match g {
                        toml::Value::String(g) => Ok(g),
                        _ => Err(anyhow!("{at}: paths is a glob or a list of globs")),
                    })
                    .collect::<Result<_>>()?,
                Some(_) => bail!("{at}: paths is a glob or a list of globs"),
            };
            compile(lang, &x.query).with_context(|| at.clone())?;
            finds.push(Find {
                engine: x.engine,
                lang,
                query: x.query,
                paths,
            });
        }
        Ok(Selector {
            name: f.name,
            record: f.record,
            side: f.side,
            finds,
            witness: f.witness.map(|w| w.run),
            file_sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
        })
    }

    /// `<dir>/<name>.toml`.
    pub fn load(dir: &Path, name: &str) -> Result<Selector> {
        check_name(name)?;
        let path = dir.join(format!("{name}.toml"));
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("selector {name}: cannot read {}", path.display()))?;
        Selector::parse(name, &text)
    }
}

/// A selector's name is letters, digits, '-', '_' and '.', not starting with '.': it names
/// `<DIR>/<name>.toml`.
pub fn check_name(name: &str) -> Result<()> {
    let ok = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    if name.is_empty() || name.starts_with('.') || !name.bytes().all(ok) {
        bail!(
            "selector {name:?}: a name is letters, digits, '-', '_' and '.' (it names {DIR}/<name>.toml)"
        );
    }
    Ok(())
}

/// A definition the grammar's tags query names (tree-sitter `tags.scm`, a `@definition.*` capture)
/// whose `@name` is one of its fields: what "the item at a location" is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Its node kind, `function_item`.
    pub kind: String,
    /// The field its name is in, `name`, and the name's node kind, `identifier`.
    pub field: String,
    pub name_kind: String,
    /// Its name, `retry_budget`.
    pub name: String,
    /// Its lines, 1-based and inclusive, as a span counts them.
    pub lines: (usize, usize),
}

impl Item {
    /// The tree-sitter query that finds it again: its kind with this name.
    pub fn query(&self) -> String {
        format!(
            r#"({} {}: ({}) @name (#eq? @name "{}")) @item"#,
            self.kind, self.field, self.name_kind, self.name
        )
    }
}

/// The innermost item of `src` whose lines hold `from..=to`, when `lang` ships a tags query. An
/// item whose name a query string cannot hold as it is (a quote, a backslash) is passed over.
pub fn item_at(lang: Lang, src: &str, from: usize, to: usize) -> Result<Option<Item>> {
    let Some(tags) = lang.tags() else {
        return Ok(None);
    };
    let q = tree_sitter::Query::new(&lang.get_ts_language(), tags)
        .map_err(|e| anyhow!("the {} tags query does not compile: {e}", lang.name()))?;
    let doc = parse(lang, src)?;
    let names = q.capture_names();
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut ms = cursor.matches(&q, doc.tree.root_node(), src.as_bytes());
    let mut best: Option<Item> = None;
    while let Some(m) = ms.next() {
        let (mut def, mut name) = (None, None);
        for c in m.captures() {
            match names[c.index as usize] {
                "name" => name = Some(c.node),
                n if n.starts_with("definition.") => def = Some(c.node),
                _ => {}
            }
        }
        let (Some(d), Some(n)) = (def, name) else {
            continue;
        };
        // its lines as a span counts them ([`items`])
        let (s, e) = (d.start_position(), d.end_position());
        let end = if e.column == 0 && e.row > s.row {
            e.row
        } else {
            e.row + 1
        };
        let lines = (s.row + 1, end);
        if lines.0 > from || to > lines.1 {
            continue;
        }
        // its name is one of its own fields
        let Some(field) = (0..d.child_count())
            .find(|&i| d.child(i) == Some(n))
            .and_then(|i| d.field_name_for_child(i))
        else {
            continue;
        };
        let Ok(text) = n.utf8_text(src.as_bytes()) else {
            continue;
        };
        if text.contains(['"', '\\']) {
            continue;
        }
        if best
            .as_ref()
            .is_some_and(|b| b.lines.1 - b.lines.0 <= lines.1 - lines.0)
        {
            continue;
        }
        best = Some(Item {
            kind: d.kind().to_string(),
            field: field.to_string(),
            name_kind: n.kind().to_string(),
            name: text.to_string(),
            lines,
        });
    }
    Ok(best)
}

/// A find's query, compiled for its language.
struct Compiled {
    query: tree_sitter::Query,
    item: u32,
}

fn compile(lang: Lang, query: &str) -> Result<Compiled> {
    compile_for(lang, query, "item")
}

/// [`compile`], its spans the nodes captured as `@<capture>`.
fn compile_for(lang: Lang, query: &str, capture: &str) -> Result<Compiled> {
    let q = tree_sitter::Query::new(&lang.get_ts_language(), query)
        .map_err(|e| anyhow!("the query does not compile for {}: {e}", lang.name()))?;
    let item = q.capture_index_for_name(capture).ok_or_else(|| {
        anyhow!("the query captures no @{capture} (the spans are its @{capture} nodes)")
    })?;
    for i in 0..q.pattern_count() {
        if let Some(p) = q.general_predicates(i).first() {
            bail!(
                "the query uses #{}, which is not evaluated here: use #eq?, #match?, #any-of? (and their not-/any- forms)",
                p.operator
            );
        }
        if !q.property_predicates(i).is_empty() {
            bail!("the query uses #is? or #is-not?, which are not evaluated here");
        }
    }
    Ok(Compiled { query: q, item })
}

/// Parse `src` with ast-grep-core.
fn parse(lang: Lang, src: &str) -> Result<StrDoc<Lang>> {
    StrDoc::try_new(src, lang).map_err(|e| anyhow!("cannot parse as {}: {e}", lang.name()))
}

/// The lines (1-based, inclusive) of each `@item` node the query matches in `doc`. A node that
/// ends at the start of a line ends on the line before.
fn items(c: &Compiled, doc: &StrDoc<Lang>) -> Vec<(usize, usize)> {
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut ms = cursor.matches(&c.query, doc.tree.root_node(), doc.src.as_bytes());
    let mut out = vec![];
    while let Some(m) = ms.next() {
        for n in m.nodes_for_capture_index(c.item) {
            let (s, e) = (n.start_position(), n.end_position());
            let to = if e.column == 0 && e.row > s.row {
                e.row
            } else {
                e.row + 1
            };
            out.push((s.row + 1, to));
        }
    }
    out
}

/// Sorted, with overlapping (and nested) ranges made one; ranges that only touch stay two.
fn merge(mut rs: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    rs.sort_unstable();
    let mut out: Vec<(usize, usize)> = vec![];
    for (a, b) in rs {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The spans (1-based inclusive line ranges, merged) a tree-sitter query in `lang` finds in `src`.
pub fn find_spans(lang: Lang, query: &str, src: &str) -> Result<Vec<(usize, usize)>> {
    find_captured(lang, query, "item", src)
}

/// [`find_spans`] of the nodes captured as `@<capture>`.
pub fn find_captured(lang: Lang, query: &str, capture: &str, src: &str) -> Result<Vec<(usize, usize)>> {
    let c = compile_for(lang, query, capture)?;
    Ok(merge(items(&c, &parse(lang, src)?)))
}

/// The node kinds that, directly above a node, belong to its place: comments, Rust attributes
/// and TypeScript decorators.
const LEADING: [&str; 6] = ["line_comment", "block_comment", "attribute_item", "comment", "decorator", "inner_attribute_item"];

pub(crate) mod attachments;
mod kind;
mod markdown;
mod rust;
mod sql;
mod web;
pub(crate) use {
    kind::KindSelector,
    markdown::MarkdownSource,
    rust::RustSource,
    sql::SqlFile,
    web::{ScriptSource, Unclean, WholeFile},
};

fn parse_clean(lang: Lang, src: &str) -> Result<StrDoc<Lang>> {
    let doc = parse(lang, src)?;
    if doc.tree.root_node().has_error() {
        bail!(
            "{} does not parse cleanly, so its places cannot be told",
            lang.name()
        );
    }
    Ok(doc)
}

fn enclosing_export(mut node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    while let Some(parent) = node.parent().filter(|p| p.kind() == "export_statement") {
        node = parent;
    }
    node
}

fn leading(node: tree_sitter::Node<'_>) -> impl Iterator<Item = tree_sitter::Node<'_>> {
    std::iter::successors(Some(node), |n| {
        let above = n.prev_sibling().filter(|a| LEADING.contains(&a.kind()))?;
        (last_line(above) >= n.start_position().row).then_some(above)
    })
    .skip(1)
}

fn last_line(node: tree_sitter::Node<'_>) -> usize {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row {
        end.row
    } else {
        end.row + 1
    }
}

fn place(node: tree_sitter::Node<'_>) -> (usize, usize) {
    let first = leading(node).last().unwrap_or(node);
    (first.start_position().row + 1, last_line(node))
}

fn kind_place(node: tree_sitter::Node<'_>, src: &str) -> (usize, usize) {
    let first = leading(node)
        .filter(|&node| !attachments::ordinary_comment(node, src))
        .last()
        .unwrap_or(node);
    (first.start_position().row + 1, last_line(node))
}

/// The places of the nodes captured as `@<capture>`, as a names registry reads them: each node
/// widened out to an enclosing `export_statement`, then upward over the comments, attributes and
/// decorators directly above it (no blank line between). A file that does not parse cleanly is
/// refused: its places cannot be told.
pub fn find_places(lang: Lang, query: &str, capture: &str, src: &str) -> Result<Vec<(usize, usize)>> {
    let c = compile_for(lang, query, capture)?;
    let doc = parse_clean(lang, src)?;
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut ms = cursor.matches(&c.query, doc.tree.root_node(), src.as_bytes());
    let mut out = vec![];
    while let Some(m) = ms.next() {
        for node in m.nodes_for_capture_index(c.item) {
            out.push(place(enclosing_export(node)));
        }
    }
    Ok(merge(out))
}

/// What cake.lock records of one selector's resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    /// sha256 of the selector file
    pub file_sha256: String,
    pub engine: String,
    /// `<crate> <version>`: ast-grep-core, tree-sitter and the grammar of each find
    pub versions: Vec<String>,
    /// sha256 over the file hash, the versions and each file the finds read (side, path, blob):
    /// the cache key, since the same inputs resolve to the same spans
    pub inputs_sha256: String,
    /// `path:+N-M` (wip lines) and `path:-N-M` (base lines; a rename's are named by its new path)
    pub spans: Vec<String>,
    /// how many changed lines the spans hold
    pub lines: usize,
    /// sha256 over each selected line as `path:+N<TAB>text<LF>` (or `path:-N`), in diff order
    pub selected_sha256: String,
    /// Each selected line as `<key> path:+N` (or `path:-N`), in diff order; the key is
    /// [`text_key`] of its text. The pressure ([`crate::pressure`]) compares these by path, side
    /// and key, not by number, so a line that only moved (a rebase onto a newer base) is the same
    /// line. `None` in a lock written before this field: no previous resolution to compare with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<Vec<String>>,
}

impl Record {
    /// How much it holds, or that it is empty (red).
    pub fn summary(&self) -> String {
        let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        let spans = count(self.spans.len(), "span");
        if self.lines == 0 {
            format!("empty (red: no changed line inside its {spans} yet)")
        } else {
            format!("{} in {spans}", count(self.lines, "changed line"))
        }
    }
}

/// What a selected line is compared by, besides its path and side: the first 16 hex digits of the
/// sha256 of its text.
pub fn text_key(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_string()
}

/// One changed line a selection holds: `path:+N` (added, wip line N) or `path:-N` (removed, base
/// line N).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atom {
    pub path: String,
    pub added: bool,
    pub n: usize,
    pub text: String,
}

impl std::fmt::Display for Atom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}{}",
            self.path,
            if self.added { '+' } else { '-' },
            self.n
        )
    }
}

/// A selector's selection over base..wip: the changed lines inside its spans. Empty is the
/// expected red state of a selector whose code is not written yet, never an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The resolution, as cake.lock records it.
    pub resolution: Record,
    /// Whether the spans are the lock's record's, reused because nothing they came from changed.
    pub cached: bool,
    /// Each changed line inside a span, in diff order.
    pub atoms: Vec<Atom>,
    runs: Vec<String>,
    held: BTreeMap<String, BTreeSet<(bool, usize)>>,
}

impl Selection {
    /// Whether line `l` of a unit of `path` is selected.
    pub fn holds(&self, path: &str, l: &Line) -> bool {
        self.held
            .get(path)
            .is_some_and(|s| s.contains(&(l.added, l.n)))
    }

    /// The selected lines as line selectors (`path:-N`, `path:+N-M`), unit by unit.
    pub fn lines(&self) -> &[String] {
        &self.runs
    }

    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }

    /// How much it holds, or that it is empty (red): its resolution's [`Record::summary`].
    pub fn summary(&self) -> String {
        self.resolution.summary()
    }

    /// Where its spans came from.
    pub fn how(&self) -> &'static str {
        if self.cached {
            "lock record reused"
        } else {
            "resolved"
        }
    }
}

/// `cake select`: the selection's summary, then each span, then each changed line it holds with
/// its text.
pub fn render(s: &Selector, sel: &Selection) -> String {
    let mut out = format!(
        "{}: {}; record {}, side {}, {}\n",
        s.name,
        sel.summary(),
        &s.record[..12],
        s.side.name(),
        sel.how()
    );
    for x in &sel.resolution.spans {
        out += &format!("span {x}\n");
    }
    for a in &sel.atoms {
        out += &format!("{a}\t{}\n", a.text);
    }
    out
}

/// A span: lines `from..=to` of `path` on the wip (`added`) or the base.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Span {
    path: String,
    added: bool,
    from: usize,
    to: usize,
}

impl std::fmt::Display for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.added { '+' } else { '-' };
        if self.from == self.to {
            write!(f, "{}:{sign}{}", self.path, self.from)
        } else {
            write!(f, "{}:{sign}{}-{}", self.path, self.from, self.to)
        }
    }
}

/// A file one or more finds read.
struct Searched {
    /// The unit path: the wip path, which also names a rename's removed lines.
    path: String,
    /// Its path on its side (a rename's source, on the base).
    at: String,
    /// On the wip (else the base).
    after: bool,
    /// The other side has no such file: a match in it is the whole file.
    whole: bool,
    blob: String,
    /// The finds (indices) that read it.
    finds: Vec<usize>,
}

/// The files the finds of `s` read: each changed text file of base..wip, on each side `s` has,
/// whose path a find's `lang` and `paths` take.
fn searched(
    repo: &Path,
    base: &str,
    wip: &str,
    us: &[Unit],
    s: &Selector,
) -> Result<Vec<Searched>> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut out = vec![];
    for u in us {
        // a unit without lines (binary, rename or mode only, empty, submodule) is never selected
        if lines(u).is_empty() || !seen.insert(u.path.as_str()) {
            continue;
        }
        let f = TextFile::of(u);
        for after in [false, true] {
            if !s.side.has(after) || (after && f.deleted) || (!after && f.created) {
                continue;
            }
            let finds: Vec<usize> = s
                .finds
                .iter()
                .enumerate()
                .filter(|(_, x)| {
                    x.lang.has(&u.path)
                        && (x.paths.is_empty() || x.paths.iter().any(|g| glob(g, &u.path)))
                })
                .map(|(i, _)| i)
                .collect();
            if finds.is_empty() {
                continue;
            }
            out.push(Searched {
                path: u.path.clone(),
                at: if after { f.new.clone() } else { f.old.clone() },
                after,
                whole: if after { f.created } else { f.deleted },
                blob: String::new(),
                finds,
            });
        }
    }
    if !out.is_empty() {
        let specs: Vec<String> = out
            .iter()
            .map(|f| format!("{}:{}", if f.after { wip } else { base }, f.at))
            .collect();
        let mut args = vec!["rev-parse"];
        args.extend(specs.iter().map(String::as_str));
        let ids = git(repo, &args, &[], None)?;
        let ids: Vec<&str> = ids.lines().collect();
        if ids.len() != out.len() {
            bail!(
                "git rev-parse: {} blob ids for {} files",
                ids.len(),
                out.len()
            );
        }
        for (f, id) in out.iter_mut().zip(ids) {
            f.blob = id.trim().to_string();
        }
    }
    Ok(out)
}

/// The versions a resolution of `s` depends on: the engine's crates and each find's grammar.
fn versions(s: &Selector) -> Vec<String> {
    let grammars: BTreeSet<&str> = s.finds.iter().map(|f| f.lang.grammar()).collect();
    VERSIONS
        .iter()
        .filter(|(c, _)| ["ast-grep-core", "tree-sitter"].contains(c) || grammars.contains(c))
        .map(|(c, v)| format!("{c} {v}"))
        .collect()
}

/// The cache key: what the spans are a function of.
fn inputs(s: &Selector, versions: &[String], files: &[Searched]) -> String {
    let mut h = Sha256::new();
    h.update(format!("selector {}\n", s.file_sha256));
    for v in versions {
        h.update(format!("{v}\n"));
    }
    for f in files {
        h.update(format!(
            "{}\t{}\t{}\t{}\t{}\n",
            if f.after { "after" } else { "before" },
            f.path,
            f.at,
            f.blob,
            if f.whole { "whole" } else { "lines" }
        ));
    }
    format!("{:x}", h.finalize())
}

/// Run every find over the files it reads. A file the diff creates (or deletes) that a find
/// matches is one span, all of it: a new file falls entirely inside whatever item selects it.
fn run(repo: &Path, s: &Selector, files: &[Searched]) -> Result<Vec<Span>> {
    let compiled: Vec<Compiled> = s
        .finds
        .iter()
        .map(|f| compile(f.lang, &f.query))
        .collect::<Result<_>>()?;
    let mut out = vec![];
    for f in files {
        let src = git(repo, &["cat-file", "blob", &f.blob], &[], None)?;
        // one parse per language a file is read in
        let mut docs: BTreeMap<Lang, StrDoc<Lang>> = BTreeMap::new();
        let mut found = vec![];
        for &i in &f.finds {
            let lang = s.finds[i].lang;
            if !docs.contains_key(&lang) {
                let doc = parse(lang, &src).with_context(|| {
                    format!(
                        "selector {}: {} ({})",
                        s.name,
                        f.at,
                        if f.after { "wip" } else { "base" }
                    )
                })?;
                docs.insert(lang, doc);
            }
            found.extend(items(&compiled[i], &docs[&lang]));
        }
        if found.is_empty() {
            continue;
        }
        let all = src.lines().count();
        let found = if f.whole && all > 0 {
            vec![(1, all)]
        } else {
            merge(found)
        };
        out.extend(found.into_iter().map(|(from, to)| Span {
            path: f.path.clone(),
            added: f.after,
            from,
            to,
        }));
    }
    out.sort();
    Ok(out)
}

/// A record's spans, back from their notation; `None` if one does not parse.
fn recorded(spans: &[String]) -> Option<Vec<Span>> {
    spans
        .iter()
        .map(|x| {
            line_selector(x).map(|(path, added, from, to)| Span {
                path: path.to_string(),
                added,
                from,
                to,
            })
        })
        .collect()
}

/// The changed lines of `us` inside `spans`, and the resolution as cake.lock records it.
fn select(
    s: &Selector,
    us: &[Unit],
    spans: Vec<Span>,
    versions: Vec<String>,
    inputs: String,
    cached: bool,
) -> Selection {
    let mut by: BTreeMap<(&str, bool), Vec<(usize, usize)>> = BTreeMap::new();
    for x in &spans {
        by.entry((x.path.as_str(), x.added))
            .or_default()
            .push((x.from, x.to));
    }
    let inside = |path: &str, l: &Line| {
        by.get(&(path, l.added))
            .is_some_and(|rs| rs.iter().any(|&(a, b)| (a..=b).contains(&l.n)))
    };
    let (mut atoms, mut runs) = (vec![], vec![]);
    let mut held: BTreeMap<String, BTreeSet<(bool, usize)>> = BTreeMap::new();
    for u in us {
        let ls = lines(u);
        let js: Vec<usize> = (0..ls.len()).filter(|&j| inside(&u.path, &ls[j])).collect();
        if js.is_empty() {
            continue;
        }
        runs.extend(line_selectors(u, &ls, &js));
        for j in js {
            let l = &ls[j];
            held.entry(u.path.clone())
                .or_default()
                .insert((l.added, l.n));
            atoms.push(Atom {
                path: u.path.clone(),
                added: l.added,
                n: l.n,
                text: l.text.clone(),
            });
        }
    }
    let mut h = Sha256::new();
    for a in &atoms {
        h.update(format!("{a}\t{}\n", a.text));
    }
    Selection {
        resolution: Record {
            name: s.name.clone(),
            file_sha256: s.file_sha256.clone(),
            engine: ENGINE.to_string(),
            versions,
            inputs_sha256: inputs,
            spans: spans.iter().map(|x| x.to_string()).collect(),
            lines: atoms.len(),
            selected_sha256: format!("{:x}", h.finalize()),
            selected: Some(
                atoms
                    .iter()
                    .map(|a| format!("{} {a}", text_key(&a.text)))
                    .collect(),
            ),
        },
        cached,
        atoms,
        runs,
        held,
    }
}

/// Resolve `s` over `base..wip`, whose units are `us`: its spans and the changed lines inside
/// them. `prev` is the lock's record of it: when nothing the spans came from changed (the same
/// inputs hash), its spans are reused and nothing is parsed. The lines are always read from `us`.
pub fn resolve(
    repo: &Path,
    base: &str,
    wip: &str,
    us: &[Unit],
    s: &Selector,
    prev: Option<&Record>,
) -> Result<Selection> {
    let files = searched(repo, base, wip, us, s)?;
    let versions = versions(s);
    let inputs = inputs(s, &versions, &files);
    let reused = prev
        .filter(|r| r.name == s.name && r.engine == ENGINE && r.inputs_sha256 == inputs)
        .and_then(|r| recorded(&r.spans));
    let (spans, cached) = match reused {
        Some(spans) => (spans, true),
        None => (run(repo, s, &files)?, false),
    };
    Ok(select(s, us, spans, versions, inputs, cached))
}

/// `cut` with the selection of every selector its slices name ([`Cut::selections`]), each read
/// from [`dir`] and resolved over `base..wip` (`us`: its units, when the caller has them; `prev`:
/// the lock whose records may be reused). A plan that names none is returned as it is.
pub fn attached<'c>(
    cut: &'c Cut,
    repo: &Path,
    base: &str,
    wip: &str,
    us: Option<&[Unit]>,
    prev: Option<&Lock>,
) -> Result<Cow<'c, Cut>> {
    let names: BTreeSet<&str> = cut
        .slices
        .iter()
        .flat_map(|s| s.selects.iter().map(String::as_str))
        .filter(|n| !cut.selections.contains_key(*n))
        .collect();
    if names.is_empty() {
        return Ok(Cow::Borrowed(cut));
    }
    let diffed;
    let us = match us {
        Some(us) => us,
        None => {
            diffed = crate::tree::units(repo, base, wip)?;
            &diffed
        }
    };
    let dir = dir(repo);
    let mut out = cut.clone();
    for name in names {
        let s = Selector::load(&dir, name)?;
        let rec = prev.and_then(|l| l.selectors.iter().find(|r| r.name == name));
        out.selections
            .insert(name.to_string(), resolve(repo, base, wip, us, &s, rec)?);
    }
    Ok(Cow::Owned(out))
}
