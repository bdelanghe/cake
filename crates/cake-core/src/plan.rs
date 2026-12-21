//! `plan` (draft a cut file from the wip), `show` (the whole cake: owners and their hunks) and
//! `move` (send one hunk to another owner by editing the cut file).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use serde::Serialize;

use crate::cut::Cut;
use crate::diff::Unit;
use crate::resolve::resolve;

const RESERVED: [&str; 2] = ["pr", "root"];

/// A quality tag's slug is a slice's id and the last segment of its branch (`quality/<slug>`):
/// lowercase letters, digits and `-`, not at either end, and not `fridge` or a reserved id.
fn quality_slug(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s != "fridge"
        && !RESERVED.contains(&s)
}

fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// A cut file that claims every path of the diff: one slice per top-level directory (`dir/**`),
/// the root files together in `pr/root`, an empty fridge. Iced as written. Every slice stands on the
/// base (`base = "main"`): its own PR on the trunk. `cake plan` then chains a slice onto another
/// only where `cake deps` finds that it needs it ([`chain_by_deps`]).
pub fn draft(units: &[Unit]) -> String {
    drafted(units, "main", None, false)
}

/// [`draft`] (with `[meta] base` when `base` is not `main`) for the repository `repo`
/// (`owner/name`), written as `[meta] repo`. On an Empathic one no slice names a path of the Nix
/// class ([`crate::cut::EMPATHIC_NIX`]), so the fridge holds it ([`Cut::never`]): a root file of
/// it is left out of `pr/root`, a directory of nothing else gets no slice, and a directory that
/// has some of it keeps its `dir/**`, whose glob reaches the Nix only as a glob does, which leaves
/// it to the fridge.
pub fn draft_in(units: &[Unit], base: &str, repo: Option<&str>) -> String {
    drafted(units, base, repo, base != "main")
}

/// Every drafter's one path: `[meta]` (`base` when `name_base`, `repo` when known), then the
/// slices, the Nix class left out on an Empathic `repo`.
fn drafted(units: &[Unit], base: &str, repo: Option<&str>, name_base: bool) -> String {
    let nix_out = repo.is_some_and(crate::cut::is_empathic);
    let meta = meta_of(base, repo, name_base);
    let body = draft_on(units, base, nix_out);
    if meta.is_empty() {
        body
    } else {
        format!("[meta]\n{meta}\n{body}")
    }
}

/// `[meta]`'s lines: `base` when `name_base`, `repo` when known.
fn meta_of(base: &str, repo: Option<&str>, name_base: bool) -> String {
    let mut meta = String::new();
    if name_base {
        meta += &format!("base = {}\n", q(base));
    }
    if let Some(r) = repo {
        meta += &format!("repo = {}\n", q(r));
    }
    meta
}

fn draft_on(units: &[Unit], trunk: &str, nix_out: bool) -> String {
    let nix = |p: &str| nix_out && crate::cut::is_empathic_nix(p);
    let mut dirs: Vec<String> = Vec::new();
    let mut root: Vec<String> = Vec::new();
    for u in units.iter().filter(|u| !nix(&u.path)) {
        match u.path.split_once('/') {
            Some((d, _)) => {
                if !dirs.iter().any(|x| x == d) {
                    dirs.push(d.to_string());
                }
            }
            None => {
                if !root.contains(&u.path) {
                    root.push(u.path.clone());
                }
            }
        }
    }
    let mut out = String::from(
        "# drafted by `cake plan`: rename, reorder and split the slices, then `cake ice`\n",
    );
    for d in &dirs {
        // `pr/root` is the root files' slice, and a directory called `pr` would read as `pr/pr`
        let id = if RESERVED.contains(&d.as_str()) {
            format!("pr/dir-{d}")
        } else {
            format!("pr/{d}")
        };
        out += &format!(
            "\n[[slice]]\nid = {}\nbase = {}\ntake = [{}]\n",
            q(&id),
            q(trunk),
            q(&format!("{d}/**"))
        );
    }
    if !root.is_empty() {
        let take: Vec<String> = root.iter().map(|p| q(p)).collect();
        out += &format!(
            "\n[[slice]]\nid = \"pr/root\"\nbase = {}\ntake = [{}]\n",
            q(trunk),
            take.join(", ")
        );
    }
    out += "\n[fridge]\ntake = []\n";
    out
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct HunkRef {
    pub path: String,
    pub id: String,
    /// The lines of the hunk the owner holds (`path:-N`, `path:+N-M`) when its lines are split
    /// among owners; empty when the owner holds all of it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    /// Added and removed lines the owner holds of the hunk: the whole hunk's when it holds all of
    /// it, else the lines its selectors name. A whole-file unit (binary, rename, mode) counts 0.
    pub added: u64,
    pub removed: u64,
}

/// The `+` and `-` lines of a hunk's text (its `@@` header and context lines are neither).
fn changed_lines(body: &str) -> (u64, u64) {
    body.lines().fold((0, 0), |(a, r), l| match l.as_bytes().first() {
        Some(b'+') => (a + 1, r),
        Some(b'-') => (a, r + 1),
        _ => (a, r),
    })
}

/// The lines named by selectors (`path:-N`, `path:+N-M`): (added, removed).
fn selected_lines(lines: &[String]) -> (u64, u64) {
    lines.iter().fold((0, 0), |(a, r), l| {
        let Some((_, range)) = l.rsplit_once(':') else {
            return (a, r);
        };
        let (sign, nums) = range.split_at(range.len().min(1));
        let (from, to) = nums.split_once('-').unwrap_or((nums, nums));
        let n = match (from.parse::<u64>(), to.parse::<u64>()) {
            (Ok(f), Ok(t)) if t >= f => t - f + 1,
            _ => 0,
        };
        if sign == "+" { (a + n, r) } else { (a, r + n) }
    })
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Owned {
    pub owner: String,
    pub hunks: Vec<HunkRef>,
}

/// Every owner (slices in order, then the fridge) with the hunks it holds; `Err` = the problems.
pub fn show(units: &[Unit], cut: &Cut) -> Result<Vec<Owned>, Vec<String>> {
    let owned =
        resolve(units, cut).map_err(|p| p.iter().map(|x| x.to_string()).collect::<Vec<_>>())?;
    Ok(owners_of(units, &owned, cut))
}

/// `show` for a caller that already resolved.
pub fn owners_of(units: &[Unit], owned: &crate::tree::Owned, cut: &Cut) -> Vec<Owned> {
    cut.slices
        .iter()
        .map(|s| s.id.clone())
        .chain(["fridge".to_string()])
        .map(|o| Owned {
            hunks: owned
                .get(&o)
                .map(|ix| {
                    ix.iter()
                        .map(|&i| {
                            let lines = owned.lines_held(&units[i], i, &o);
                            let (added, removed) = if lines.is_empty() {
                                changed_lines(&units[i].body)
                            } else {
                                selected_lines(&lines)
                            };
                            HunkRef {
                                path: units[i].path.clone(),
                                id: units[i].id.clone(),
                                lines,
                                added,
                                removed,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
            owner: o,
        })
        .collect()
}

/// Send the hunk `path#id` (or the lines `path:+N-M` / `path:-N-M`, as `cake deps` names a split
/// hunk's) to `owner` (a slice id or `fridge`): drop the selector from wherever it was named and
/// add it to the target. A hunk or line selector outranks any path or glob, so it wins.
/// Comments in the file are not kept.
pub fn move_hunk(plan: &str, selector: &str, owner: &str) -> Result<String> {
    if !selector.contains('#') && crate::resolve::line_selector(selector).is_none() {
        bail!("move takes a hunk selector path#id (see `cake list`), got {selector:?}");
    }
    let mut t: toml::Table = toml::from_str(plan)?;
    let mut found = false;
    if let Some(toml::Value::Array(slices)) = t.get_mut("slice") {
        for s in slices {
            let tbl = s
                .as_table_mut()
                .ok_or_else(|| anyhow!("slice is not a table"))?;
            let hit = tbl.get("id").and_then(|v| v.as_str()) == Some(owner);
            found |= hit;
            edit_take(tbl, selector, hit);
        }
    }
    let fridge_key = ["fridge", "box", "hold"]
        .into_iter()
        .find(|k| t.contains_key(*k))
        .unwrap_or("fridge");
    let hit = owner == "fridge";
    found |= hit;
    let f = t
        .entry(fridge_key)
        .or_insert_with(|| toml::Value::Table(Default::default()));
    edit_take(
        f.as_table_mut()
            .ok_or_else(|| anyhow!("fridge is not a table"))?,
        selector,
        hit,
    );
    if !found {
        bail!("no owner {owner:?}: use a slice id from the plan or `fridge`");
    }
    Ok(toml::to_string(&t)?)
}

fn edit_take(tbl: &mut toml::Table, selector: &str, add: bool) {
    let take = tbl
        .entry("take")
        .or_insert_with(|| toml::Value::Array(vec![]));
    if let Some(a) = take.as_array_mut() {
        a.retain(|v| v.as_str() != Some(selector));
        if add {
            a.push(toml::Value::String(selector.to_string()));
        }
    }
}

/// [`draft_in`] with `[meta] base = "<stand>"` on top even when it is `main`: a cake drafted on a
/// pop's stand (`cake new --from-pop`). On an Empathic `repo` the Nix stays in the fridge, as
/// [`draft_in`] leaves it.
pub fn draft_with_base(units: &[Unit], base: &str, repo: Option<&str>) -> String {
    drafted(units, base, repo, true)
}

/// `plan` (as drafted by [`draft_with_base`]) with `[meta] trunk = "<trunk>"` under its base: the
/// branch GitHub has, when `base` is a remote-tracking ref like `origin/main`.
pub fn set_trunk(plan: &str, base: &str, trunk: &str) -> String {
    let at = format!("base = {}\n", q(base));
    plan.replacen(&at, &format!("{at}trunk = {}\n", q(trunk)), 1)
}

/// Chain the slices `deps` says need one another: a slice that needs another slice's hunks stands
/// on it (`base` = that slice), the one it needs moved before it when it came later. One
/// dependency per slice can be expressed this way; a slice that needs two chains keeps its base
/// and `cake deps` / `ice` name it.
/// Returns the new plan and the edges made (slice, the slice it now stands on).
pub fn chain_by_deps(
    plan: &str,
    deps: &[crate::deps::Dep],
) -> Result<(String, Vec<(String, String)>)> {
    let mut t: toml::Table = toml::from_str(plan)?;
    let Some(toml::Value::Array(slices)) = t.get_mut("slice") else {
        return Ok((plan.to_string(), vec![]));
    };
    let mut ids: Vec<String> = slices
        .iter()
        .map(|s| {
            s.get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let mut made: Vec<(String, String)> = vec![];
    for d in deps {
        let (Some(i), Some(j)) = (
            ids.iter().position(|x| *x == d.needs),
            ids.iter().position(|x| *x == d.has),
        ) else {
            continue;
        };
        if i == j || made.iter().any(|(n, _)| *n == d.needs) {
            continue;
        }
        let mut i = i;
        if j > i {
            // the slice it needs comes later: move that one just before it, if nothing stands on it
            let stands_on_it = slices
                .iter()
                .any(|s| s.get("base").and_then(|v| v.as_str()) == Some(d.has.as_str()));
            if stands_on_it || made.iter().any(|(n, _)| *n == d.has) {
                continue;
            }
            let moved = slices.remove(j);
            slices.insert(i, moved);
            let id = ids.remove(j);
            ids.insert(i, id);
            i += 1;
        }
        if let Some(tbl) = slices[i].as_table_mut() {
            tbl.insert("base".into(), toml::Value::String(d.has.clone()));
            made.push((d.needs.clone(), d.has.clone()));
        }
    }
    Ok((toml::to_string(&t)?, made))
}

/// What a toss took out of the plan, enough to put it back: `kind` is `slice` or `fridge`.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Tossed {
    pub kind: String,
    /// where the slice was in the plan (unused for the fridge)
    pub index: usize,
    pub id: String,
    /// the slice (or fridge) table, as TOML
    pub toml: String,
}

/// Take slice `id` (or, named, `fridge`: its `take`, keeping `never`) out of the plan. Refuses an unknown id and a slice another
/// slice names as its `base`. Returns the new plan and what was taken. Comments are not kept.
pub fn toss_slice(plan: &str, id: &str) -> Result<(String, Tossed)> {
    let mut t: toml::Table = toml::from_str(plan)?;
    if id == "fridge" {
        let key = ["fridge", "box", "hold"]
            .into_iter()
            .find(|k| t.contains_key(*k))
            .ok_or_else(|| anyhow!("the plan has no fridge"))?;
        let old = t.remove(key).expect("found above");
        let mut empty = toml::Table::new();
        empty.insert("take".into(), toml::Value::Array(vec![]));
        // `never` is what no slice may serve, a protection rather than fridge contents: it stays
        if let Some(never) = old.get("never") {
            empty.insert("never".into(), never.clone());
        }
        t.insert("fridge".into(), toml::Value::Table(empty));
        let taken = Tossed {
            kind: "fridge".into(),
            index: 0,
            id: id.into(),
            toml: toml::to_string(&old)?,
        };
        return Ok((toml::to_string(&t)?, taken));
    }
    let Some(toml::Value::Array(slices)) = t.get_mut("slice") else {
        bail!("the plan has no slices");
    };
    let Some(index) = slices
        .iter()
        .position(|s| s.get("id").and_then(|v| v.as_str()) == Some(id))
    else {
        bail!("no slice {id:?} in the plan");
    };
    // a slice stands on `id` when its `base` names it, or when it has no `base` and comes right
    // after it ([`crate::cut::Cut::parents`])
    if let Some(dep) = slices
        .iter()
        .enumerate()
        .filter_map(|(j, s)| s.get("id").and_then(|v| v.as_str()).map(|i| (j, i, s)))
        .find(|(j, _, s)| match s.get("base").and_then(|v| v.as_str()) {
            Some(b) => b == id,
            None => *j == index + 1,
        })
        .map(|(_, i, _)| i.to_string())
    {
        bail!("{dep} is based on {id}; toss or re-base {dep} first");
    }
    let removed = slices.remove(index);
    let taken = Tossed {
        kind: "slice".into(),
        index,
        id: id.into(),
        toml: toml::to_string(&removed)?,
    };
    Ok((toml::to_string(&t)?, taken))
}

/// Put back what [`toss_slice`] took.
pub fn untoss(plan: &str, taken: &Tossed) -> Result<String> {
    let mut t: toml::Table = toml::from_str(plan)?;
    let table: toml::Table = toml::from_str(&taken.toml)?;
    if taken.kind == "fridge" {
        t.insert("fridge".into(), toml::Value::Table(table));
        t.remove("box");
        t.remove("hold");
    } else {
        let slices = t
            .entry("slice")
            .or_insert_with(|| toml::Value::Array(vec![]))
            .as_array_mut()
            .ok_or_else(|| anyhow!("slice is not an array"))?;
        if slices
            .iter()
            .any(|s| s.get("id").and_then(|v| v.as_str()) == Some(taken.id.as_str()))
        {
            bail!("the plan already has a slice {}", taken.id);
        }
        let at = taken.index.min(slices.len());
        slices.insert(at, toml::Value::Table(table));
    }
    Ok(toml::to_string(&t)?)
}

/// What [`from_intents`] decided, beside the plan it wrote: what a dry run prints.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct IntentReport {
    /// Each slice: its id and the intent records it was derived from, oldest first.
    pub slices: Vec<(String, Vec<String>)>,
    /// A quality (its slug and intents) whose names' places meet no hunk of the diff.
    pub no_hunks: Vec<(String, Vec<String>)>,
    /// (slice, name) for a `selector:<name>` tag that is neither a registry name nor a
    /// `cake/selectors/<name>.toml` in the wip.
    pub undefined_selectors: Vec<(String, String)>,
    /// The hunks no quality's places reach, as the fridge takes them.
    pub fridge: Vec<String>,
    /// The same hunks by file and wip lines (`path:12-18`; `path` for a whole-file change).
    pub fridge_lines: Vec<String>,
    /// Every record the cut read, cited as (record id, the wip commit it was read at).
    pub pins: Vec<(String, String)>,
    /// (slice, name, file, first line, last line): each name's places at that commit, which
    /// decided the slice's hunks.
    pub regions: Vec<(String, String, String, usize, usize)>,
    /// Pathless selector matches pinned at the wip commit.
    pub matches: Vec<crate::names::Match>,
    /// (name, file) for data shared with unmatched items at the wip commit.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub shared_data: BTreeSet<(String, String)>,
    /// (slice, the slice it stands on) for each `after:` tag: the stack the quals declare.
    pub stack: Vec<(String, String)>,
    /// (slice, `path:+n`): each line no selector reaches that followed a new symbol to a slice, and
    /// (slice, `path:-n`) each removed line that went with the added lines replacing it. The slice
    /// is `fridge` for a reached line that left its slice for the fridge.
    pub followed: Vec<(String, String)>,
    /// (slice, `path:+n`, word): each line left in its slice though it names a word only the fridge
    /// defines, because it is not a whole line ([`whole_line`]): moving it would break the code.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<(String, String, String)>,
}

/// One quality: the intents that share a `quality:<slug>` tag, the records tagged
/// `intent:<id>` for them, and the registry names they cite.
struct Purpose<'a> {
    id: String,
    intents: Vec<&'a crate::qual::Record>,
    records: Vec<&'a crate::qual::Record>,
    names: Vec<String>,
    selectors: Vec<String>,
    /// The slice it stands on, from its intents' `after:<slug>` tag: the slices form a stack.
    after: Option<String>,
}

/// The identifiers of a line (letters, digits and `_`, not starting with a digit, three or more
/// long): the words [`crate::tree::words_at`] looks for in the base, as `git grep -w` sees words.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| w.len() >= 3 && !w.as_bytes()[0].is_ascii_digit())
}

/// `text` with what its quotes hold blanked: `"…"`, `'…'` and `` `…` `` on the line, a quote
/// with no partner left as it is. A word in a string (SQL's `'admin.refund'`, a log message) is
/// data, not a name the code calls.
fn unquoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['"', '\'', '`']) {
        let q = rest[i..].chars().next().unwrap_or('"');
        match rest[i + 1..].find(q) {
            Some(j) => {
                out.push_str(&rest[..i]);
                out.push(' ');
                rest = &rest[i + 1 + j + 1..];
            }
            None => {
                out.push_str(&rest[..=i]);
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A column a SQL `CREATE TABLE` body defines: a line `<name> <type> …` whose type is a SQL type
/// (`event_id TEXT NOT NULL,`). A constraint line (`PRIMARY KEY (…)`) defines nothing.
fn sql_column(text: &str) -> Option<&str> {
    const TYPES: [&str; 26] = [
        "TEXT", "INTEGER", "INT", "BIGINT", "SMALLINT", "REAL", "BLOB", "NUMERIC", "DECIMAL",
        "BOOLEAN", "BOOL", "TIMESTAMP", "TIMESTAMPTZ", "DATE", "DATETIME", "VARCHAR", "CHAR",
        "UUID", "JSON", "JSONB", "SERIAL", "BIGSERIAL", "DOUBLE", "FLOAT", "BYTEA", "TIME",
    ];
    const NOT: [&str; 7] = ["PRIMARY", "FOREIGN", "UNIQUE", "CHECK", "CONSTRAINT", "KEY", "INDEX"];
    let mut it = text.split_whitespace();
    let name = it.next()?.trim_matches('"');
    let ty = it.next()?;
    let ty = ty
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let ident = !name.is_empty()
        && !name.as_bytes()[0].is_ascii_digit()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (ident && !NOT.contains(&name.to_ascii_uppercase().as_str()) && TYPES.contains(&ty.as_str()))
        .then_some(name)
}

/// The names a line defines: the word after `fn`, `struct`, `enum`, `trait`, `type`, `const`,
/// `static`, `mod`, `function`, `class`, `interface`, `TABLE` (past `IF NOT EXISTS`) or `COLUMN`,
/// the name of a `pub` field (`pub name: T`, `pub(crate) name: T`), and a SQL column ([`sql_column`]).
fn defines(text: &str) -> Vec<&str> {
    const KEYS: [&str; 15] = [
        "fn", "struct", "enum", "trait", "type", "const", "static", "mod", "function", "class",
        "interface", "TABLE", "table", "COLUMN", "column",
    ];
    const SKIP: [&str; 6] = ["IF", "NOT", "EXISTS", "if", "not", "exists"];
    let toks: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty())
        .collect();
    let field = text.trim_start().strip_prefix("pub").and_then(|rest| {
        let rest = ["(crate)", "(super)"]
            .iter()
            .find_map(|v| rest.strip_prefix(v))
            .unwrap_or(rest);
        let rest = rest.strip_prefix(' ')?.trim_start();
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
        (end > 0 && rest[end..].starts_with(':') && !rest[end..].starts_with("::"))
            .then_some(&rest[..end])
    });
    toks.iter()
        .enumerate()
        .filter(|(_, t)| KEYS.contains(*t))
        .filter_map(|(k, _)| toks[k + 1..].iter().find(|n| !SKIP.contains(*n)).copied())
        .chain(field)
        .chain(sql_column(text))
        .collect()
}

/// Whether `text` stands alone as a line of code: a `//` comment, or a statement, field, arm or
/// element that ends in `;` or `,` and closes every bracket it opens (outside `"` and `` ` ``
/// strings). Only such a line can leave its slice without breaking the code around it.
fn whole_line(text: &str) -> bool {
    let t = text.trim();
    if t.starts_with("//") {
        return true;
    }
    if !(t.ends_with(';') || t.ends_with(',')) {
        return false;
    }
    let mut open: Vec<char> = vec![];
    let (mut quote, mut escaped): (Option<char>, bool) = (None, false);
    for c in t.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '`' => quote = Some(c),
            '(' | '[' | '{' => open.push(c),
            ')' | ']' | '}' => {
                let opener = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if open.pop() != Some(opener) {
                    return false;
                }
            }
            _ => {}
        }
    }
    quote.is_none() && open.is_empty()
}

/// The added lines that replace removed line `j` of `ls`: the added lines, not [`neutral`], of
/// its run of changes.
fn replacing(ls: &[crate::diff::Line], j: usize) -> Vec<usize> {
    (0..ls.len())
        .filter(|b| ls[*b].added && ls[*b].block == ls[j].block && !neutral(&ls[*b].text))
        .collect()
}

/// New symbols follow their slice. An added line no selector reaches (not blank or brackets only,
/// not in a `.qual`) goes to a slice when every word it names that the base lacks (`base_has`
/// answers which the base holds) is a word of some slice's own added lines: to the first slice, in
/// stack order, by which all of them exist. A line that names no new word, or one only the fridge
/// has, stays in the fridge. A line a selector reaches moves up the stack when it names a new
/// word ([`defines`]) first defined by a later slice: to the latest such slice, so a call into a
/// later slice's code waits for it. Only its code counts, not what its quotes hold ([`unquoted`]):
/// a SQL string naming `refund` is not a call to a later `fn refund`. A blank or bracket-only line between two lines this moves to
/// one slice, or after the last of them in its hunk, goes with them. A removed line no selector
/// reaches goes with the added lines that replace it (its run of changes, no context between),
/// when this moved them all to one slice: an edited line moves whole, never added twice.
///
/// Then the fridge leg: a reached line naming a new word that the fridge's own added lines define
/// ([`defines`]) and no slice up to its own does leaves for the fridge, with the removed lines it
/// replaces, so the slice keeps the base's line. What a leaving line defines leaves with it, so
/// this repeats until nothing more leaves. A line that is not whole ([`whole_line`]), one line of
/// a longer statement, is left in place and named instead of breaking the code around it.
///
/// Returns each line moved, as (slice or `fridge`, `path:+n`), then each removed line, as (slice
/// or `fridge`, `path:-n`); and each line left in place, as (slice, `path:+n`, word).
#[allow(clippy::type_complexity)]
fn follow_new_symbols(
    units: &[Unit],
    owner: &mut [HunkOwner],
    purposes: &[Purpose],
    served: &dyn Fn(&str) -> bool,
    base_has: &dyn Fn(&BTreeSet<String>) -> Result<BTreeSet<String>>,
) -> Result<(Vec<(String, String)>, Vec<(String, String, String)>)> {
    let lines: Vec<Vec<crate::diff::Line>> = units.iter().map(crate::diff::lines).collect();
    let at = |o: &HunkOwner, j: usize| match o {
        HunkOwner::Whole(x) => *x,
        HunkOwner::Lines(v) => v[j],
    };
    let open = |k: usize| served(&units[k].path) && !is_qual(&units[k].path);
    let mut used: Vec<BTreeSet<&str>> = vec![BTreeSet::new(); purposes.len()];
    // the first slice, in stack order, whose own added lines define a word
    let mut defined: std::collections::BTreeMap<&str, usize> = Default::default();
    let mut asked: BTreeSet<String> = BTreeSet::new();
    for (k, ls) in lines.iter().enumerate().filter(|(k, _)| open(*k)) {
        for (j, l) in ls.iter().enumerate().filter(|(_, l)| l.added) {
            if !neutral(&l.text) {
                asked.extend(words(&l.text).map(str::to_string));
            }
            if let Some(i) = at(&owner[k], j) {
                used[i].extend(words(&l.text));
                for w in defines(&l.text) {
                    let d = defined.entry(w).or_insert(i);
                    *d = (*d).min(i);
                }
            }
        }
    }
    let first = |w: &str| (0..purposes.len()).find(|i| used[*i].contains(w));
    let in_base = base_has(&asked)?;
    let mut moved = vec![];
    for (k, ls) in lines.iter().enumerate().filter(|(k, _)| open(*k)) {
        let mut each: Vec<Option<usize>> = (0..ls.len()).map(|j| at(&owner[k], j)).collect();
        let mut by_rule = vec![false; ls.len()];
        for (j, l) in ls.iter().enumerate() {
            if !l.added || neutral(&l.text) {
                continue;
            }
            if let Some(a) = each[j] {
                let own = defines(&l.text);
                let code = unquoted(&l.text);
                let later = words(&code)
                    .filter(|w| !in_base.contains(*w) && !own.contains(w))
                    .filter_map(|w| defined.get(w).copied())
                    .max()
                    .filter(|d| *d > a);
                if let Some(d) = later {
                    each[j] = Some(d);
                    by_rule[j] = true;
                    moved.push((
                        purposes[d].id.clone(),
                        format!("{}:+{}", units[k].path, l.n),
                    ));
                }
                continue;
            }
            let fresh: Vec<&str> = words(&l.text).filter(|w| !in_base.contains(*w)).collect();
            let slices: Option<Vec<usize>> = fresh.iter().map(|&w| first(w)).collect();
            if let Some(i) = slices.and_then(|s| s.into_iter().max()) {
                each[j] = Some(i);
                by_rule[j] = true;
                moved.push((
                    purposes[i].id.clone(),
                    format!("{}:+{}", units[k].path, l.n),
                ));
            }
        }
        if !by_rule.contains(&true) {
            continue;
        }
        // a neutral line goes with the moved lines around it
        for j in 0..ls.len() {
            if each[j].is_some() || !ls[j].added || !neutral(&ls[j].text) {
                continue;
            }
            let before = (0..j).rev().find(|b| !neutral(&ls[*b].text) || by_rule[*b]);
            let after = (j + 1..ls.len()).find(|a| !neutral(&ls[*a].text));
            let join = before
                .filter(|b| by_rule[*b])
                .filter(|b| after.is_none_or(|a| by_rule[a] && each[a] == each[*b]));
            if let Some(b) = join {
                each[j] = each[b];
                by_rule[j] = true;
            }
        }
        // a removed line goes with the added lines that replace it
        for j in 0..ls.len() {
            if ls[j].added || each[j].is_some() {
                continue;
            }
            let telling = replacing(ls, j);
            let to = telling.first().and_then(|b| each[*b]).filter(|i| {
                telling.iter().all(|b| each[*b] == Some(*i)) && telling.iter().any(|b| by_rule[*b])
            });
            if let Some(i) = to {
                each[j] = Some(i);
                moved.push((
                    purposes[i].id.clone(),
                    format!("{}:-{}", units[k].path, ls[j].n),
                ));
            }
        }
        owner[k] = match each.first() {
            Some(f) if each.iter().all(|o| o == f) => HunkOwner::Whole(*f),
            _ => HunkOwner::Lines(each),
        };
    }
    // the fridge leg: what only the fridge defines, a slice's line does not name
    let mut slice_defs: Vec<BTreeMap<&str, usize>> = vec![BTreeMap::new(); purposes.len()];
    let mut fridge_defs: BTreeSet<&str> = BTreeSet::new();
    for (k, ls) in lines.iter().enumerate().filter(|(k, _)| open(*k)) {
        for (j, l) in ls.iter().enumerate().filter(|(_, l)| l.added) {
            for w in defines(&l.text) {
                match at(&owner[k], j) {
                    Some(i) => *slice_defs[i].entry(w).or_default() += 1,
                    None => {
                        fridge_defs.insert(w);
                    }
                }
            }
        }
    }
    let mut each: Vec<Vec<Option<usize>>> = lines
        .iter()
        .enumerate()
        .map(|(k, ls)| (0..ls.len()).map(|j| at(&owner[k], j)).collect())
        .collect();
    let mut settled: Vec<Vec<bool>> = lines.iter().map(|ls| vec![false; ls.len()]).collect();
    let mut dropped = settled.clone();
    let mut left = vec![];
    // until nothing more leaves: a line that leaves takes what it defines with it
    let mut changed = true;
    while changed {
        changed = false;
        for (k, ls) in lines.iter().enumerate().filter(|(k, _)| open(*k)) {
            for (j, l) in ls.iter().enumerate() {
                let Some(a) = each[k][j] else {
                    continue;
                };
                if !l.added || settled[k][j] || neutral(&l.text) {
                    continue;
                }
                let own = defines(&l.text);
                let only_fridge = words(&l.text).find(|w| {
                    !in_base.contains(*w)
                        && !own.contains(w)
                        && fridge_defs.contains(w)
                        && slice_defs[..=a]
                            .iter()
                            .all(|d| d.get(w).is_none_or(|n| *n == 0))
                });
                let Some(w) = only_fridge else {
                    continue;
                };
                settled[k][j] = true;
                let at_line = format!("{}:+{}", units[k].path, l.n);
                if !whole_line(&l.text) {
                    left.push((purposes[a].id.clone(), at_line, w.to_string()));
                    continue;
                }
                each[k][j] = None;
                dropped[k][j] = true;
                changed = true;
                moved.push(("fridge".to_string(), at_line));
                for d in own {
                    if let Some(n) = slice_defs[a].get_mut(d) {
                        *n -= 1;
                    }
                    fridge_defs.insert(d);
                }
            }
        }
    }
    for (k, ls) in lines.iter().enumerate().filter(|(k, _)| open(*k)) {
        if !dropped[k].contains(&true) {
            continue;
        }
        // a removed line goes with the added lines that replace it: the slice keeps the base's
        for j in 0..ls.len() {
            let telling = replacing(ls, j);
            if ls[j].added
                || each[k][j].is_none()
                || telling.is_empty()
                || !telling.iter().all(|b| dropped[k][*b])
            {
                continue;
            }
            each[k][j] = None;
            moved.push((
                "fridge".to_string(),
                format!("{}:-{}", units[k].path, ls[j].n),
            ));
        }
        let e = std::mem::take(&mut each[k]);
        owner[k] = match e.first() {
            Some(f) if e.iter().all(|o| o == f) => HunkOwner::Whole(*f),
            _ => HunkOwner::Lines(e),
        };
    }
    Ok((moved, left))
}

/// Order `purposes` so each stands after the one its `after:` names, keeping plan order
/// otherwise. Refuses, naming it, an `after:` that names no other slice, and a cycle.
fn stack<'a>(purposes: Vec<Purpose<'a>>, refused: &mut Vec<String>) -> Vec<Purpose<'a>> {
    let ids: Vec<String> = purposes.iter().map(|p| p.id.clone()).collect();
    for p in &purposes {
        let stray = p.after.as_ref().filter(|a| **a == p.id || !ids.contains(a));
        if let Some(a) = stray {
            refused.push(format!("{}: after:{a} names no other slice", p.id));
        }
    }
    let mut rest = purposes;
    let mut out: Vec<Purpose> = vec![];
    while !rest.is_empty() {
        let ready = rest.iter().position(|p| {
            p.after
                .as_ref()
                .is_none_or(|a| *a == p.id || !ids.contains(a) || out.iter().any(|q| q.id == *a))
        });
        match ready {
            Some(k) => out.push(rest.remove(k)),
            None => {
                // sorted, so the message does not hang on plan order
                let mut ring: Vec<&str> = rest.iter().map(|p| p.id.as_str()).collect();
                ring.sort_unstable();
                refused.push(format!("after: tags make a cycle: {}", ring.join(", ")));
                out.append(&mut rest);
            }
        }
    }
    out
}

/// The wip lines a hunk spans: its added lines, else (a hunk that only removes) the line its
/// `+c,d` header starts at. `None` for a whole-file unit.
fn wip_lines(u: &Unit) -> Option<(usize, usize)> {
    let added: Vec<usize> = crate::diff::lines(u)
        .iter()
        .filter(|l| l.added)
        .map(|l| l.n)
        .collect();
    if let (Some(lo), Some(hi)) = (added.iter().min(), added.iter().max()) {
        return Some((*lo, *hi));
    }
    let head = u.body.lines().next()?;
    let plus = head.split_whitespace().find(|w| w.starts_with('+'))?;
    let start: usize = plus[1..].split(',').next()?.parse().ok()?;
    Some((start, start))
}

/// What one hunk goes to: all of it to one owner (`None`: the fridge), or each of its changed
/// lines ([`crate::diff::lines`], by index) to its own.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HunkOwner {
    Whole(Option<usize>),
    Lines(Vec<Option<usize>>),
}

/// A line git may attach to the neighbouring item when it aligns a diff: blank, or only closing
/// brackets and separators (`}`, `});`, `},`, `)`, `];`). It goes with the lines around it.
fn neutral(text: &str) -> bool {
    text.trim().chars().all(|c| "{}()[];,".contains(c))
}

/// Whether `path` is a records file: its hunks route by each record's subject, never by places.
fn is_qual(path: &str) -> bool {
    path == ".qual" || path.ends_with("/.qual") || path.ends_with(".qual")
}

/// Who owns one changed line of `u`: the qualities (indices) whose places hold it. A record line
/// of a `.qual` goes with the quality whose records hold its id or whose names hold its subject.
fn line_owners(u: &Unit, l: &crate::diff::Line, purposes: &[Purpose], names: &crate::names::Names) -> Vec<usize> {
    if is_qual(&u.path) {
        let v: serde_json::Value = serde_json::from_str(&l.text).unwrap_or_default();
        let (id, subject) = (v["id"].as_str().unwrap_or(""), v["subject"].as_str().unwrap_or(""));
        return (0..purposes.len())
            .filter(|i| {
                let p = &purposes[*i];
                (!id.is_empty() && p.records.iter().any(|r| r.id == id))
                    || (!subject.is_empty() && p.names.iter().any(|n| n == subject))
            })
            .collect();
    }
    if !l.added {
        return vec![];
    }
    (0..purposes.len())
        .filter(|i| {
            purposes[*i].names.iter().any(|n| {
                names[n]
                    .places
                    .iter()
                    .any(|(file, first, last)| *file == u.path && (*first..=*last).contains(&l.n))
            })
        })
        .collect()
}

/// One hunk's owners, by selectors alone (`git diff -U0`, each hunk judged by its wip lines):
/// - each added line belongs to every quality one of whose places holds it; a line two
///   qualities reach is refused;
/// - blank and bracket-only lines ([`neutral`]) go with the lines around them;
/// - a hunk that only removes belongs to a quality one of whose places holds both of its
///   neighbouring wip lines, else to the fridge;
/// - all its other lines one quality's: the hunk is that quality's; none reached: the fridge's;
/// - else the hunk is split at place boundaries, the lines no place reaches to the fridge; a
///   hunk that removes lines is not split, and refuses the cut;
/// - a `.qual` hunk's records go each with its quality ([`line_owners`]), the rest to the fridge.
fn assign(
    u: &Unit,
    purposes: &[Purpose],
    names: &crate::names::Names,
    base_names: &crate::names::Names,
) -> std::result::Result<HunkOwner, String> {
    let ls = crate::diff::lines(u);
    let label = |i: usize| -> String {
        let p = &purposes[i];
        let n = p
            .names
            .iter()
            .find(|n| names[*n].all_places().any(|(f, _, _)| f == u.path))
            .or(p.names.first())
            .cloned()
            .unwrap_or_default();
        format!("{} ({n})", p.id)
    };
    if ls.is_empty() {
        // one atom (a whole-file change): the qualities with a place in the file
        let reach: Vec<usize> = (0..purposes.len())
            .filter(|i| {
                purposes[*i]
                    .names
                    .iter()
                    .any(|n| names[n].places.iter().any(|(f, _, _)| *f == u.path))
            })
            .collect();
        return match reach.as_slice() {
            [] => Ok(HunkOwner::Whole(None)),
            [i] => Ok(HunkOwner::Whole(Some(*i))),
            [i, j, ..] => Err(format!(
                "{}#{} (whole file): reached by {} and {}",
                u.path,
                u.id,
                label(*i),
                label(*j)
            )),
        };
    }
    let mut each: Vec<Option<usize>> = Vec::with_capacity(ls.len());
    let mut matched = false;
    let base_path = crate::tree::TextFile::of(u).old;
    for l in &ls {
        let mut owners = line_owners(u, l, purposes, names);
        if !is_qual(&u.path) {
            let (at, file) = if l.added {
                (names, &u.path)
            } else {
                (base_names, &base_path)
            };
            for (i, purpose) in purposes.iter().enumerate() {
                if purpose.names.iter().any(|n| {
                    at.get(n)
                        .is_some_and(|p| crate::names::contains_line(p.match_places(), file, l.n))
                }) {
                    matched = true;
                    if !owners.contains(&i) {
                        owners.push(i);
                    }
                }
            }
        }
        match owners.as_slice() {
            [] => each.push(None),
            [i] => each.push(Some(*i)),
            [i, j, ..] => {
                return Err(format!(
                    "{}#{} ({}:{}{}): reached by {} and {}",
                    u.path,
                    u.id,
                    u.path,
                    if l.added { "+" } else { "-" },
                    l.n,
                    label(*i),
                    label(*j)
                ));
            }
        }
    }
    // Kind matches give exact coverage on each side of the diff.
    if matched || is_qual(&u.path) {
        return Ok(match each.first() {
            Some(first) if each.iter().all(|o| o == first) => HunkOwner::Whole(*first),
            _ => HunkOwner::Lines(each),
        });
    }
    if !ls.iter().any(|l| l.added) {
        // only removes: the quality whose one place holds both neighbouring wip lines
        let head = u.body.lines().next().and_then(crate::diff::hunk_range);
        let Some((_, _, c, _)) = head else {
            return Ok(HunkOwner::Whole(None));
        };
        let reach: Vec<usize> = (0..purposes.len())
            .filter(|i| {
                purposes[*i].names.iter().any(|n| {
                    names[n]
                        .places
                        .iter()
                        .any(|(f, a, b)| *f == u.path && *a <= c.max(1) && c + 1 <= *b)
                })
            })
            .collect();
        return match reach.as_slice() {
            [] => Ok(HunkOwner::Whole(None)),
            [i] => Ok(HunkOwner::Whole(Some(*i))),
            [i, j, ..] => Err(format!(
                "{}#{} (removes after line {c}): reached by {} and {}",
                u.path,
                u.id,
                label(*i),
                label(*j)
            )),
        };
    }
    let telling: Vec<usize> = (0..ls.len())
        .filter(|j| ls[*j].added && !neutral(&ls[*j].text))
        .collect();
    let mut owners: Vec<Option<usize>> = telling.iter().map(|j| each[*j]).collect();
    owners.sort_unstable();
    owners.dedup();
    match owners.as_slice() {
        [] => return Ok(HunkOwner::Whole(None)),
        [one] => return Ok(HunkOwner::Whole(*one)),
        _ => {}
    }
    if ls.iter().any(|l| !l.added) {
        let who: Vec<String> = owners
            .iter()
            .map(|o| o.map_or("the fridge".to_string(), label))
            .collect();
        return Err(format!(
            "{}#{}: its lines are {}'s, and it removes lines too, so it is not split",
            u.path,
            u.id,
            who.join(" and ")
        ));
    }
    // split: a neutral line goes with the telling line before it, else the one after
    let out: Vec<Option<usize>> = (0..ls.len())
        .map(|j| match telling.iter().rev().find(|t| **t <= j) {
            Some(t) => each[*t],
            None => each[telling[0]],
        })
        .collect();
    Ok(HunkOwner::Lines(out))
}

/// A plan derived from the wip's intent records and the names registry resolved at one wip
/// commit `wip` (`cake plan --from-intents`, and every verb that reads the plan when none is
/// there). Selectors alone decide which hunks a slice takes: what a record says about lines or
/// files does not.
///
/// - One slice per quality: the `intent` records that cite a registry name (as their subject, or
///   a `selector:<name>` tag on them or on a record tagged `intent:<id>` for them, or as the
///   subject of such a record), grouped by their `quality:<slug>` tag. The slug is the slice's id
///   (no ordinal, no number). Its branch is `quality/<slug>`, or `pr/<slug>` on Empathic
///   repositories to match their existing slice-branch push policy. An intent citing no name drives nothing; one that cites a name but has no
///   `quality:` tag, or one whose slug is not a slice name, refuses the cut, naming it.
/// - Its `take`: the hunks of base..wip that meet a place of one of its names
///   ([`crate::names::resolve_for`] at `wip`). A file whose every hunk it holds is taken by path. Its
///   `selects`: the `selector:<name>` tags that name a `cake/selectors/<name>.toml` of `selectors`.
/// - The fridge takes every hunk no quality's places meet; the report lists them by file and lines.
/// - Kind selectors cut changed lines at the boundaries of their matches. Legacy selectors use
///   hunk ownership rules, and a `.qual` hunk goes by each record's subject.
/// - Refused, naming them: a selector of a cited name that finds nothing at `wip`, two selectors
///   whose places overlap ([`crate::names::check`]), a line two qualities reach, and a hunk that
///   removes lines and would have to split under legacy hunk ownership.
/// - The report pins every record read as (id, `wip`) and lists each name's places, so the same
///   inputs give the same cut; the plan carries them as comments.
/// - Every slice stands on the base; the caller chains them where `cake deps` finds one needs
///   another ([`chain_by_deps`]), as for a drafted plan.
/// - `[meta]` as [`draft_in`] writes it: `base` when not `main`, `repo` when known (the Nix class
///   of an Empathic repository left to the fridge's `never`).
pub fn from_intents(
    units: &[Unit],
    records: &[crate::qual::Record],
    base: &str,
    repo: Option<&str>,
    selectors: &[String],
    names: &crate::names::Names,
    wip: &str,
) -> Result<(String, IntentReport)> {
    from_intents_with_base(
        units,
        records,
        base,
        repo,
        selectors,
        names,
        &Default::default(),
        wip,
    )
}

/// Derive a plan with base-side kind matches for removed lines.
#[allow(clippy::too_many_arguments)]
pub fn from_intents_with_base(
    units: &[Unit],
    records: &[crate::qual::Record],
    base: &str,
    repo: Option<&str>,
    selectors: &[String],
    names: &crate::names::Names,
    base_names: &crate::names::Names,
    wip: &str,
) -> Result<(String, IntentReport)> {
    // every word is the base's: no line follows a new symbol
    let all = |w: &BTreeSet<String>| -> Result<BTreeSet<String>> { Ok(w.clone()) };
    from_intents_at(
        units, records, base, repo, selectors, names, base_names, wip, &all,
    )
}

/// The freeze: [`from_intents_with_base`], and then the lines no selector reaches follow the new
/// symbols they name ([`follow_new_symbols`]); `base_has` says which words the base holds
/// ([`crate::tree::words_at`] at the base). Slices whose intents carry `after:<slug>` stand on that
/// slice, in that order, and are not chained by `cake deps`.
#[allow(clippy::too_many_arguments)]
pub fn from_intents_at(
    units: &[Unit],
    records: &[crate::qual::Record],
    base: &str,
    repo: Option<&str>,
    selectors: &[String],
    names: &crate::names::Names,
    base_names: &crate::names::Names,
    wip: &str,
    base_has: &dyn Fn(&BTreeSet<String>) -> Result<BTreeSet<String>>,
) -> Result<(String, IntentReport)> {
    let empathic = repo.is_some_and(crate::cut::is_empathic);
    let served = |p: &str| !(empathic && crate::cut::is_empathic_nix(p));
    let mut rep = IntentReport::default();
    let mut purposes: Vec<Purpose> = vec![];
    let mut untagged: Vec<String> = vec![];
    let named = |r: &crate::qual::Record| -> Vec<String> {
        let mut out: Vec<String> = vec![];
        if names.contains_key(&r.subject) {
            out.push(r.subject.clone());
        }
        for n in r.tags.iter().filter_map(|t| t.strip_prefix("selector:")) {
            if names.contains_key(n) && !out.iter().any(|o| o == n) {
                out.push(n.to_string());
            }
        }
        out
    };
    for r in records.iter().filter(|r| r.kind == "intent") {
        let tag = format!("intent:{}", r.id);
        let cites = !named(r).is_empty()
            || records
                .iter()
                .any(|c| c.tags.contains(&tag) && !named(c).is_empty());
        if !cites {
            continue;
        }
        // a slice is derived only from a qual: its `quality:<slug>` tag is the slice's id, and its
        // branch is the tag with `:` turned into `/`. An intent with no such tag drives nothing and
        // refuses the cut, naming it
        let id = match r.tags.iter().find_map(|t| t.strip_prefix("quality:")) {
            Some(slug) if quality_slug(slug) => slug.to_string(),
            Some(slug) => {
                untagged.push(format!(
                    "intent {}: quality:{slug} is not a slice name (lowercase letters, digits and \
                     `-`; no `:` or `/`; not fridge, {})",
                    r.id,
                    RESERVED.join(", ")
                ));
                continue;
            }
            None => {
                untagged.push(format!(
                    "intent {}: no quality:<slug> tag, and a slice is derived only from a qual",
                    r.id
                ));
                continue;
            }
        };
        let at = match purposes.iter().position(|p| p.id == id) {
            Some(i) => i,
            None => {
                purposes.push(Purpose {
                    id,
                    intents: vec![],
                    records: vec![],
                    names: vec![],
                    selectors: vec![],
                    after: None,
                });
                purposes.len() - 1
            }
        };
        purposes[at].intents.push(r);
    }
    // the stack: a quality stands on the one its intents' `after:<slug>` tag names
    for p in &mut purposes {
        let mut afters: Vec<&str> = p
            .intents
            .iter()
            .flat_map(|r| r.tags.iter().filter_map(|t| t.strip_prefix("after:")))
            .collect();
        afters.sort_unstable();
        afters.dedup();
        match afters.as_slice() {
            [] => {}
            [a] => p.after = Some(a.to_string()),
            _ => untagged.push(format!(
                "{}: after:{}: a slice stands on one slice",
                p.id,
                afters.join(" and after:")
            )),
        }
    }
    let mut purposes = stack(purposes, &mut untagged);
    rep.stack = purposes
        .iter()
        .filter_map(|p| p.after.clone().map(|a| (p.id.clone(), a)))
        .collect();
    for p in &mut purposes {
        let ids: Vec<String> = p.intents.iter().map(|r| r.id.clone()).collect();
        let tags: Vec<String> = ids.iter().map(|id| format!("intent:{id}")).collect();
        p.records = records
            .iter()
            .filter(|r| ids.contains(&r.id) || r.tags.iter().any(|t| tags.contains(t)))
            .collect();
        for r in p.records.clone() {
            for n in named(r) {
                if !p.names.contains(&n) {
                    p.names.push(n);
                }
            }
            for name in r.tags.iter().filter_map(|t| t.strip_prefix("selector:")) {
                if names.contains_key(name) {
                    continue;
                }
                if selectors.iter().any(|s| s == name) {
                    if !p.selectors.iter().any(|s| s == name) {
                        p.selectors.push(name.to_string());
                    }
                } else if !rep
                    .undefined_selectors
                    .iter()
                    .any(|(s, n)| *s == p.id && n == name)
                {
                    rep.undefined_selectors
                        .push((p.id.clone(), name.to_string()));
                }
            }
        }
    }
    // the selectors must cut cleanly before any hunk is given: every selector finds a place, no
    // two places overlap (one name cited by two qualities is such an overlap)
    let mut refused: Vec<String> = untagged;
    let cited: Vec<&str> = purposes
        .iter()
        .flat_map(|p| p.names.iter().map(String::as_str))
        .collect();
    if let Err(e) = crate::names::check(names, &cited) {
        refused.push(format!("{e:#}"));
    }
    let mut matches = BTreeMap::new();
    for (i, p) in purposes.iter().enumerate() {
        let mut pins = vec![];
        for n in &p.names {
            if let Some(q) = purposes[..i].iter().find(|q| q.names.contains(n)) {
                refused.push(format!("{n}: cited by {} and {}", q.id, p.id));
            }
            for (f, a, b) in names[n].all_places() {
                rep.regions
                    .push((p.id.clone(), n.clone(), f.to_owned(), a, b));
            }
            pins.extend(
                names[n]
                    .selectors
                    .iter()
                    .flat_map(|s| s.matches.iter().cloned()),
            );
            rep.shared_data.extend(
                names[n]
                    .shared_data
                    .iter()
                    .map(|file| (n.clone(), file.clone())),
            );
        }
        if !pins.is_empty() {
            crate::names::Match::sort(&mut pins);
            rep.matches.extend(pins.iter().cloned());
            matches.insert(p.id.as_str(), pins);
        }
    }
    crate::names::Match::sort(&mut rep.matches);
    // each hunk's owners, line by line ([`assign`]); a line two qualities reach refuses the cut
    let mut owner: Vec<HunkOwner> = vec![HunkOwner::Whole(None); units.len()];
    for (k, u) in units.iter().enumerate() {
        if !served(&u.path) {
            continue;
        }
        match assign(u, &purposes, names, base_names) {
            Ok(o) => owner[k] = o,
            Err(e) => refused.push(e),
        }
    }
    if refused.is_empty() {
        (rep.followed, rep.left) =
            follow_new_symbols(units, &mut owner, &purposes, &served, base_has)?;
    }
    if !refused.is_empty() {
        bail!(
            "base..{wip} is not cut, nothing derived:\n  {}",
            refused.join("\n  ")
        );
    }
    // what an owner takes: a file whose every served hunk it holds whole by path, a hunk it holds
    // whole by `path#id`, and the lines it holds of a split hunk as `path:+N-M`
    let take_of = |o: Option<usize>| -> Vec<String> {
        let mut take: Vec<String> = vec![];
        let mut put = |sel: String| {
            if !take.contains(&sel) {
                take.push(sel);
            }
        };
        for (i, u) in units.iter().enumerate() {
            if !served(&u.path) {
                continue;
            }
            match &owner[i] {
                HunkOwner::Whole(x) if *x == o => {
                    let whole = units
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| v.path == u.path)
                        .all(|(j, _)| owner[j] == HunkOwner::Whole(o));
                    put(if whole {
                        u.path.clone()
                    } else {
                        format!("{}#{}", u.path, u.id)
                    });
                }
                HunkOwner::Whole(_) => {}
                HunkOwner::Lines(v) => {
                    let js: Vec<usize> = (0..v.len()).filter(|j| v[*j] == o).collect();
                    if !js.is_empty() {
                        let ls = crate::diff::lines(u);
                        for s in crate::resolve::line_selectors(u, &ls, &js) {
                            put(s);
                        }
                    }
                }
            }
        }
        take
    };
    let list = |xs: &[String]| xs.iter().map(|x| q(x)).collect::<Vec<_>>().join(", ");
    let mut out = format!(
        "# derived by `cake plan --from-intents` at {wip} from the wip's intent records and the names registry:\n# one slice per quality, its hunks those its names' selectors reach; a plan file, when there\n# is one, is read instead\n"
    );
    let meta = meta_of(base, repo, base != "main");
    if !meta.is_empty() {
        out += &format!("\n[meta]\n{meta}");
    }
    let mut emitted: Vec<String> = vec![];
    for (i, p) in purposes.iter().enumerate() {
        let ids: Vec<String> = p.intents.iter().map(|r| r.id.clone()).collect();
        for r in &p.records {
            if !rep.pins.iter().any(|(id, _)| *id == r.id) {
                rep.pins.push((r.id.clone(), wip.to_string()));
            }
        }
        let take = take_of(Some(i));
        if take.is_empty() {
            rep.no_hunks.push((p.id.clone(), ids));
            continue;
        }
        // it stands on the nearest slice below it in the stack that has hunks, else the base
        let mut on = p.after.clone();
        while let Some(a) = on.clone() {
            if emitted.contains(&a) {
                break;
            }
            on = purposes.iter().find(|q| q.id == a).and_then(|q| q.after.clone());
        }
        emitted.push(p.id.clone());
        out += &format!(
            "\n# from {}\n",
            p.records
                .iter()
                .map(|r| format!("{}@{wip}", r.id))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for n in &p.names {
            let at: Vec<String> = names[n]
                .all_places()
                .map(|(f, a, b)| format!("{f}:{a}-{b}"))
                .collect();
            out += &format!("# {n}: {}\n", at.join(", "));
        }
        out += &format!(
            "[[slice]]\nid = {}\nhead = {}\nbase = {}\ntake = [{}]\n",
            q(&p.id),
            q(&format!("{}/{}", if empathic { "pr" } else { "quality" }, p.id)),
            q(on.as_deref().unwrap_or(base)),
            list(&take)
        );
        if !p.selectors.is_empty() {
            out += &format!("selects = [{}]\n", list(&p.selectors));
        }
        rep.slices.push((p.id.clone(), ids));
    }
    rep.fridge = take_of(None);
    for (k, u) in units.iter().enumerate().filter(|(_, u)| served(&u.path)) {
        match &owner[k] {
            HunkOwner::Whole(None) => rep.fridge_lines.push(match wip_lines(u) {
                Some((a, b)) => format!("{}:{a}-{b}", u.path),
                None => u.path.clone(),
            }),
            HunkOwner::Whole(Some(_)) => {}
            HunkOwner::Lines(v) => {
                let js: Vec<usize> = (0..v.len()).filter(|j| v[*j].is_none()).collect();
                if !js.is_empty() {
                    let ls = crate::diff::lines(u);
                    rep.fridge_lines
                        .extend(crate::resolve::line_selectors(u, &ls, &js));
                }
            }
        }
    }
    // the scripts a name's test or pattern selectors did not read: they do not parse cleanly
    let mut skipped = String::new();
    for p in &purposes {
        for n in &p.names {
            for s in &names[n].selectors {
                for file in &s.skipped_unclean {
                    skipped += &format!("# {n}: skipped unclean {file}\n");
                }
            }
        }
    }
    // the lines the fridge leg could not move: they name what only the fridge defines
    for (s, l, w) in &rep.left {
        skipped += &format!(
            "# {s}: left {l}: it names {w}, which only the fridge defines, and is not a whole line\n"
        );
    }
    if !skipped.is_empty() {
        out += &format!("\n{skipped}");
    }
    out += &format!("\n[fridge]\ntake = [{}]\n", list(&rep.fridge));
    if !matches.is_empty() {
        out.push('\n');
        out += &toml::to_string(&BTreeMap::from([("matches", matches)]))?;
    }
    Ok((out, rep))
}

#[cfg(test)]
mod intent_tests {
    use super::*;
    use crate::cut::Cut;

    fn unit(path: &str, id: &str, plus: usize, added: usize) -> Unit {
        let body: String = format!("@@ -{plus},0 +{plus},{added} @@\n")
            + &(0..added).map(|k| format!("+l{k}\n")).collect::<String>();
        Unit {
            path: path.into(),
            id: id.into(),
            header: format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n"),
            body,
            whole_file: false,
        }
    }

    fn rec(id: &str, subject: &str, kind: &str, summary: &str, at: &str, tags: &[&str]) -> String {
        serde_json::json!({"type": "annotation", "id": id, "subject": subject, "created_at": at,
            "body": {"kind": kind, "summary": summary, "tags": tags}})
        .to_string()
    }

    /// A registry of quote selectors, `(name, path, text)`, resolved over `files`.
    fn names(sels: &[(&str, &str, &str)], files: &[(&str, &str)]) -> crate::names::Names {
        let mut reg = serde_json::Map::new();
        for (n, path, exact) in sels {
            let (group, token) = n.split_once('.').unwrap();
            let g = reg
                .entry(group.to_string())
                .or_insert_with(|| serde_json::json!({}));
            g[token] = serde_json::json!({"$description": format!("the {token}"),
                "$value": [{"type": "quote", "path": path, "exact": exact}]});
        }
        let text = serde_json::Value::Object(reg).to_string();
        crate::names::resolve_with(&text, |p| {
            files
                .iter()
                .find(|(f, _)| *f == p)
                .map(|(_, t)| t.to_string())
        })
        .unwrap()
    }

    /// migrations.rs: lines 10-12 the orders table, 80-81 something else.
    fn migrations() -> String {
        (1..=90)
            .map(|i| match i {
                10..=12 => format!("orders {i}\n"),
                _ => format!("line {i}\n"),
            })
            .collect()
    }

    #[test]
    fn a_hunk_inside_a_names_places_is_its_qualitys_and_one_outside_every_place_is_the_fridges() {
        let units = [
            unit("crates/store/src/migrations.rs", "m1", 10, 3),
            unit("crates/store/src/migrations.rs", "m2", 80, 2),
            unit("web/BuyPage.svelte", "b1", 1, 4),
            unit("web/Other.svelte", "o1", 1, 1),
            unit(".qual", "q1", 1, 1),
        ];
        let m = migrations();
        let n = names(
            &[
                ("pay.orders-table", "crates/store/src/migrations.rs", "orders 10\norders 11\norders 12"),
                ("pay.buy-page", "web/BuyPage.svelte", "<h1>\nBuy credits\n</h1>\n<p>"),
            ],
            &[
                ("crates/store/src/migrations.rs", &m),
                ("web/BuyPage.svelte", "<h1>\nBuy credits\n</h1>\n<p>\n"),
            ],
        );
        let text = [
            // its subject is a file and its span says 80: neither decides anything
            rec(
                "int-schema",
                "crates/store/src/migrations.rs:80:81",
                "intent",
                "ClaxBot purchases and orders have a place to be recorded: migration 74",
                "2026-12-01T00:00:00Z",
                &[
                    "selector:pay.orders-table",
                    "selector:table:credit_orders",
                    "quality:orders-recorded",
                ],
            ),
            rec(
                "int-buy",
                "pay.buy-page",
                "intent",
                "feat(shell): a buy page for ClaxBot credits",
                "2026-12-02T00:00:00Z",
                &["quality:buy-page"],
            ),
            // a record on a file, tagged for the buy page's intent, takes nothing by itself
            rec(
                "claim-1",
                "web/Other.svelte",
                "pass",
                "the banner links to it",
                "2026-12-03T00:00:00Z",
                &["intent:int-buy"],
            ),
            // an intent citing no name drives nothing
            rec(
                "int-loose",
                "web/Other.svelte",
                "intent",
                "a loose idea",
                "2026-12-04T00:00:00Z",
                &[],
            ),
        ]
        .join("\n");
        let records = crate::qual::parse(&text);
        let (plan, rep) = from_intents(
            &units,
            &records,
            "main",
            None,
            &["table:credit_orders".into()],
            &n,
            "wipsha",
        )
        .unwrap();
        let cut = Cut::parse(&plan).unwrap();
        assert!(!plan.contains("title ="), "{plan}");
        let ids: Vec<&str> = cut.slices.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            ["orders-recorded", "buy-page"],
            "a slice's id is its quality tag's slug"
        );
        // its branch is the tag with `:` turned into `/`, with no prefix
        assert_eq!(cut.slices[1].head.as_deref(), Some("quality/buy-page"));
        // the orders table is lines 10-12: the hunk there is its, the hunk at 80 is not
        assert_eq!(cut.slices[0].take, ["crates/store/src/migrations.rs#m1"]);
        assert_eq!(cut.slices[0].selects, ["table:credit_orders"]);
        assert_eq!(cut.slices[1].take, ["web/BuyPage.svelte"]);
        assert_eq!(
            cut.fridge.take,
            ["crates/store/src/migrations.rs#m2", "web/Other.svelte", ".qual"]
        );
        assert_eq!(
            rep.fridge_lines,
            [
                "crates/store/src/migrations.rs:80-81",
                "web/Other.svelte:1-1",
                ".qual:1-1"
            ]
        );
        // what and where, pinned: the records at the wip commit, each name's places
        assert!(rep.pins.contains(&("claim-1".into(), "wipsha".into())));
        assert!(!rep.pins.iter().any(|(id, _)| id == "int-loose"));
        assert!(rep.regions.contains(&(
            ids[0].to_string(),
            "pay.orders-table".into(),
            "crates/store/src/migrations.rs".into(),
            10,
            12
        )));
        assert!(plan.contains("# pay.orders-table: crates/store/src/migrations.rs:10-12"), "{plan}");
        assert!(plan.contains("int-buy@wipsha"), "{plan}");
        // the derived id finds its intent again: the PR's title comes from it
        let (intents, _) = crate::qual::for_slice(ids[1], &[], &records);
        assert_eq!(intents[0].id, "int-buy");
    }

    fn raw(path: &str, id: &str, body: &str) -> Unit {
        Unit {
            path: path.into(),
            id: id.into(),
            header: format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n"),
            body: body.into(),
            whole_file: false,
        }
    }

    /// one.first on a.rs's `x1`, two.second on its `x3`; an intent on each.
    fn two(units: &[Unit], file: &str) -> Result<(Cut, IntentReport)> {
        let n = names(
            &[("one.first", "a.rs", "x1"), ("two.second", "a.rs", "x3")],
            &[("a.rs", file)],
        );
        let text = [
            rec("i1", "one.first", "intent", "The first quality", "2026-12-01T00:00:00Z", &["quality:first-quality"]),
            rec("i2", "two.second", "intent", "The second quality", "2026-12-02T00:00:00Z", &["quality:second-quality"]),
        ]
        .join("\n");
        let records = crate::qual::parse(&text);
        let (plan, rep) = from_intents(units, &records, "main", None, &[], &n, "w")?;
        Ok((Cut::parse(&plan)?, rep))
    }

    #[test]
    fn a_pure_addition_two_qualities_reach_is_split_at_their_places_and_the_rest_is_the_fridges() {
        let (cut, rep) = two(&[unit("a.rs", "h1", 1, 3)], "x1\nx2\nx3\n").unwrap();
        let ids: Vec<&str> = cut.slices.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["first-quality", "second-quality"]);
        assert_eq!(cut.slices[0].take, ["a.rs:+1"]);
        assert_eq!(cut.slices[1].take, ["a.rs:+3"]);
        assert_eq!(cut.fridge.take, ["a.rs:+2"]);
        assert_eq!(rep.fridge_lines, ["a.rs:+2"]);
    }

    #[test]
    fn a_hunk_two_qualities_reach_that_also_removes_lines_is_refused_naming_both() {
        let u = raw("a.rs", "h1", "@@ -1,1 +1,3 @@\n-old\n+x1\n+x2\n+x3\n");
        let err = two(&[u], "x1\nx2\nx3\n").unwrap_err().to_string();
        assert!(err.contains("a.rs#h1"), "{err}");
        assert!(err.contains("first-quality (one.first)") && err.contains("second-quality (two.second)"), "{err}");
        assert!(err.contains("removes lines too"), "{err}");
    }

    #[test]
    fn blank_and_bracket_lines_go_with_their_neighbours_and_a_removal_with_the_place_around_it() {
        let file = "x1\n}\n\nx3\nx3b\n";
        // x1 and its closing lines; a removal between lines 4 and 5, inside two.second's place
        // only if that place is 4-5: it is 4-4, so the removal is the fridge's
        let units = [
            raw("a.rs", "h1", "@@ -0,0 +1,3 @@\n+x1\n+}\n+\n"),
            raw("a.rs", "h2", "@@ -9,1 +4,0 @@\n-gone\n"),
        ];
        let (cut, _) = two(&units, file).unwrap();
        assert_eq!(cut.slices[0].take, ["a.rs#h1"]);
        assert_eq!(cut.fridge.take, ["a.rs#h2"]);
        let n = names(&[("one.first", "a.rs", "x1"), ("two.second", "a.rs", "x3\nx3b")], &[("a.rs", file)]);
        let text = [
            rec("i1", "one.first", "intent", "The first quality", "2026-12-01T00:00:00Z", &["quality:first-quality"]),
            rec("i2", "two.second", "intent", "The second quality", "2026-12-02T00:00:00Z", &["quality:second-quality"]),
        ]
        .join("\n");
        let (plan, _) = from_intents(&units, &crate::qual::parse(&text), "main", None, &[], &n, "w").unwrap();
        let cut = Cut::parse(&plan).unwrap();
        assert_eq!(cut.slices[1].take, ["a.rs#h2"]);
    }

    #[test]
    fn a_quality_tag_names_the_slice() {
        let n = names(&[("one.first", "a.rs", "x1")], &[("a.rs", "x1\n")]);
        let text = rec("i1", "one.first", "intent", "The first quality", "2026-12-01T00:00:00Z", &["quality:orders-listed"]);
        let (plan, _) = from_intents(&[unit("a.rs", "h1", 1, 1)], &crate::qual::parse(&text), "main", None, &[], &n, "w").unwrap();
        let cut = Cut::parse(&plan).unwrap();
        assert_eq!(cut.slices[0].id, "orders-listed");
        assert_eq!(cut.slices[0].head.as_deref(), Some("quality/orders-listed"));
        let (plan, _) = from_intents(&[unit("a.rs", "h1", 1, 1)], &crate::qual::parse(&text), "main", Some("empathic/facto"), &[], &n, "w").unwrap();
        let cut = Cut::parse(&plan).unwrap();
        assert_eq!(cut.slices[0].id, "orders-listed");
        assert_eq!(cut.slices[0].head.as_deref(), Some("pr/orders-listed"));
    }

    /// A slice is derived only from a qual: an intent that cites a name with no `quality:` tag, or
    /// whose tag is not a slice name, refuses the cut, naming the intent.
    #[test]
    fn an_intent_with_no_quality_tag_or_a_bad_one_refuses_the_cut_naming_it() {
        let n = names(&[("one.first", "a.rs", "x1")], &[("a.rs", "x1\n")]);
        let cut_with = |tags: &[&str]| {
            let text = rec("i1", "one.first", "intent", "The first quality", "2026-12-01T00:00:00Z", tags);
            from_intents(&[unit("a.rs", "h1", 1, 1)], &crate::qual::parse(&text), "main", None, &[], &n, "w")
                .map(|_| ())
                .map_err(|e| format!("{e:#}"))
        };
        let e = cut_with(&[]).unwrap_err();
        assert!(e.contains("intent i1: no quality:<slug> tag"), "{e}");
        for bad in ["quality:pay/one", "quality:Pay", "quality:fridge", "quality:-x", "quality:a:b"] {
            let e = cut_with(&[bad]).unwrap_err();
            assert!(e.contains("intent i1:") && e.contains("is not a slice name"), "{bad}: {e}");
        }
        assert!(cut_with(&["quality:one-2"]).is_ok());
    }

    #[test]
    fn a_qual_hunks_records_go_each_with_the_quality_their_subject_names() {
        let mine = rec("c1", "one.first", "pass", "it holds", "2026-12-03T00:00:00Z", &[]);
        let other = rec("c2", "web/x.ts", "pass", "elsewhere", "2026-12-03T00:00:00Z", &[]);
        let units = [
            unit("a.rs", "h1", 1, 1),
            raw(".qual", "q1", &format!("@@ -0,0 +1,2 @@\n+{mine}\n+{other}\n")),
        ];
        let (cut, _) = two(&units, "x1\nx2\nx3\n").unwrap();
        assert_eq!(cut.slices[0].take, ["a.rs", ".qual:+1"]);
        assert_eq!(cut.fridge.take, [".qual:+2"]);
    }

    #[test]
    fn a_name_that_resolves_to_nothing_at_the_wip_is_refused_naming_it() {
        let units = [unit("a.rs", "h1", 1, 1)];
        let n = names(
            &[("pay.gone", "a.rs", "not there"), ("pay.here", "a.rs", "x1")],
            &[("a.rs", "x1\n")],
        );
        let text = [
            rec("i1", "pay.here", "intent", "Here it is", "2026-12-01T00:00:00Z", &["selector:pay.gone", "quality:here"]),
        ]
        .join("\n");
        let records = crate::qual::parse(&text);
        let err = from_intents(&units, &records, "origin/main", Some("o/r"), &[], &n, "w")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("pay.gone selector 0 (quote) on a.rs: resolves to nothing (0 matches)"),
            "{err}"
        );
        assert!(!err.contains("pay.here"), "{err}");
    }

    #[test]
    fn a_purpose_slug_leaves_out_the_commit_kind_the_small_words_and_the_numbers() {
        use crate::qual::purpose_slug;
        assert_eq!(
            purpose_slug("feat(shell): buy ClaxBot credits from the banner"),
            "buy-claxbot-credits-banner"
        );
        assert_eq!(
            purpose_slug("Slice 00: schema 72-80 for pay"),
            "slice-schema-pay"
        );
        assert_eq!(purpose_slug("OAuth2 sign-in"), "oauth2-sign");
        assert_eq!(purpose_slug("1 2 3"), "");
    }
}

#[cfg(test)]
mod size_tests {
    use super::{changed_lines, selected_lines};

    #[test]
    fn a_hunk_counts_its_plus_and_minus_lines_and_not_its_context() {
        let body = "@@ -1,3 +1,4 @@\n a\n-b\n+B\n+C\n d\n";
        assert_eq!(changed_lines(body), (2, 1));
        assert_eq!(changed_lines(""), (0, 0));
    }

    #[test]
    fn line_selectors_count_each_line_of_a_range() {
        let ls = ["a.txt:-3".to_string(), "a.txt:-7-9".to_string(), "a.txt:+4-5".to_string()];
        assert_eq!(selected_lines(&ls), (2, 4));
    }
}

#[cfg(test)]
mod freeze_tests {
    use super::*;
    use crate::cut::Cut;

    /// A hunk adding `lines` at wip line `plus`.
    fn unit(path: &str, id: &str, plus: usize, lines: &[&str]) -> Unit {
        Unit {
            path: path.into(),
            id: id.into(),
            header: format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n"),
            body: format!("@@ -{},0 +{plus},{} @@\n", plus - 1, lines.len())
                + &lines.iter().map(|l| format!("+{l}\n")).collect::<String>(),
            whole_file: false,
        }
    }

    fn intent(id: &str, subject: &str, tags: &[&str]) -> String {
        serde_json::json!({"type": "annotation", "id": id, "subject": subject,
            "created_at": "2026-12-17T00:00:00Z",
            "body": {"kind": "intent", "summary": id, "tags": tags}})
        .to_string()
    }

    /// Quote selectors `(name, path, exact)` resolved over `files`.
    fn names(sels: &[(&str, &str, &str)], files: &[(&str, &str)]) -> crate::names::Names {
        let mut reg = serde_json::json!({});
        for (n, path, exact) in sels {
            let (group, token) = n.split_once('.').unwrap();
            if reg.get(group).is_none() {
                reg[group] = serde_json::json!({});
            }
            reg[group][token] = serde_json::json!({"$description": format!("the {token}"),
                "$value": [{"type": "quote", "path": path, "exact": exact}]});
        }
        crate::names::resolve_with(&reg.to_string(), |p| {
            files
                .iter()
                .find(|(f, _)| *f == p)
                .map(|(_, t)| t.to_string())
        })
        .unwrap()
    }

    const ORDERS: &str = "fn grant() { AuditKind::AdminRefund; }";
    const CATALOG: &str = "fn publish() { AuditKind::PackPublished; }";

    fn pay_names() -> crate::names::Names {
        names(
            &[
                ("pay.orders", "src/orders.rs", ORDERS),
                ("pay.catalog", "src/catalog.rs", CATALOG),
            ],
            &[
                ("src/orders.rs", &format!("{ORDERS}\n")),
                ("src/catalog.rs", &format!("{CATALOG}\n")),
            ],
        )
    }

    /// The pay quals: grant-once, then pack-catalog on it.
    fn pay_records(catalog_tags: &[&str]) -> Vec<crate::qual::Record> {
        crate::qual::parse(
            &[
                intent("i-orders", "pay.orders", &["quality:grant-once"]),
                intent("i-catalog", "pay.catalog", catalog_tags),
            ]
            .join("\n"),
        )
    }

    /// The base holds every word but the three the wip adds.
    fn base_has(w: &BTreeSet<String>) -> Result<BTreeSet<String>> {
        let new = ["AdminRefund", "PackPublished", "QueueDrained"];
        Ok(w.iter()
            .filter(|x| !new.contains(&x.as_str()))
            .cloned()
            .collect())
    }

    fn freeze(units: &[Unit], records: &[crate::qual::Record]) -> Result<(String, IntentReport)> {
        let n = pay_names();
        from_intents_at(
            units,
            records,
            "main",
            None,
            &[],
            &n,
            &Default::default(),
            "wipsha",
            &base_has,
        )
    }

    fn pay_units() -> Vec<Unit> {
        vec![
            unit("src/orders.rs", "o1", 1, &[ORDERS]),
            unit("src/catalog.rs", "c1", 1, &[CATALOG]),
            unit(
                "src/audit.rs",
                "a1",
                10,
                &[
                    "    AdminRefund,",
                    "    PackPublished,",
                    "    AdminRefund | PackPublished => true,",
                    "    QueueDrained,",
                    "    count: 7,",
                ],
            ),
            unit(
                "src/audit.rs",
                "a2",
                30,
                &["    PackPublished => 2,", "    }"],
            ),
        ]
    }

    #[test]
    fn an_after_tag_stacks_a_slice_on_the_one_it_names() {
        let records = pay_records(&["quality:pack-catalog", "after:grant-once"]);
        let (plan, rep) = freeze(&pay_units(), &records).unwrap();
        let cut = Cut::parse(&plan).unwrap();
        let stack: Vec<(&str, Option<&str>)> = cut
            .slices
            .iter()
            .map(|s| (s.id.as_str(), s.base.as_deref()))
            .collect();
        assert_eq!(
            stack,
            [
                ("grant-once", Some("main")),
                ("pack-catalog", Some("grant-once"))
            ]
        );
        assert_eq!(
            rep.stack,
            [("pack-catalog".to_string(), "grant-once".to_string())]
        );
    }

    #[test]
    fn an_after_tag_orders_the_stack_whatever_order_the_records_come_in() {
        let records = crate::qual::parse(
            &[
                intent(
                    "i-catalog",
                    "pay.catalog",
                    &["quality:pack-catalog", "after:grant-once"],
                ),
                intent("i-orders", "pay.orders", &["quality:grant-once"]),
            ]
            .join("\n"),
        );
        let (plan, _) = freeze(&pay_units(), &records).unwrap();
        let ids: Vec<String> = Cut::parse(&plan)
            .unwrap()
            .slices
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["grant-once", "pack-catalog"]);
    }

    #[test]
    fn an_after_tag_naming_no_slice_or_making_a_cycle_refuses_the_cut() {
        let stray = pay_records(&["quality:pack-catalog", "after:migrations"]);
        let e = format!("{:#}", freeze(&pay_units(), &stray).unwrap_err());
        assert!(
            e.contains("pack-catalog: after:migrations names no other slice"),
            "{e}"
        );

        let ring = crate::qual::parse(
            &[
                intent(
                    "i-orders",
                    "pay.orders",
                    &["quality:grant-once", "after:pack-catalog"],
                ),
                intent(
                    "i-catalog",
                    "pay.catalog",
                    &["quality:pack-catalog", "after:grant-once"],
                ),
            ]
            .join("\n"),
        );
        let e = format!("{:#}", freeze(&pay_units(), &ring).unwrap_err());
        assert!(
            e.contains("after: tags make a cycle: grant-once, pack-catalog"),
            "{e}"
        );
    }

    #[test]
    fn a_line_no_selector_reaches_follows_the_new_symbols_it_names() {
        let records = pay_records(&["quality:pack-catalog", "after:grant-once"]);
        let (plan, rep) = freeze(&pay_units(), &records).unwrap();
        let followed: Vec<(&str, &str)> = rep
            .followed
            .iter()
            .map(|(s, l)| (s.as_str(), l.as_str()))
            .collect();
        assert_eq!(
            followed,
            [
                // its one new symbol exists from grant-once on
                ("grant-once", "src/audit.rs:+10"),
                ("pack-catalog", "src/audit.rs:+11"),
                // it names grant-once's and pack-catalog's: the first slice holding both
                ("pack-catalog", "src/audit.rs:+12"),
                ("pack-catalog", "src/audit.rs:+30"),
            ]
        );
        let cut = Cut::parse(&plan).unwrap();
        let catalog = cut.slices.iter().find(|s| s.id == "pack-catalog").unwrap();
        // the closing bracket after the moved line goes with it: the whole hunk is the slice's
        assert!(
            catalog.take.contains(&"src/audit.rs#a2".to_string()),
            "{plan}"
        );
        // a new symbol only the fridge has, and a line naming no new word, stay in the fridge
        assert_eq!(rep.fridge_lines, ["src/audit.rs:+13-14"], "{plan}");
    }

    #[test]
    fn an_edited_line_follows_its_new_symbol_with_the_line_it_replaces() {
        // a re-export gains one new name in each of two lines; a context line parts them
        let edit = Unit {
            path: "src/model.ts".into(),
            id: "m1".into(),
            header:
                "diff --git a/src/model.ts b/src/model.ts\n--- a/src/model.ts\n+++ b/src/model.ts\n"
                    .into(),
            body: concat!(
                "@@ -10,3 +10,3 @@\n",
                "-export { banner, credits } from \"./meter\";\n",
                "+export { banner, credits, PackPublished } from \"./meter\";\n",
                " \n",
                "-export { meter } from \"./orders\";\n",
                "+export { meter, AdminRefund } from \"./orders\";\n",
            )
            .into(),
            whole_file: false,
        };
        let mut units = pay_units();
        units.push(edit);
        let records = pay_records(&["quality:pack-catalog", "after:grant-once"]);
        let (plan, rep) = freeze(&units, &records).unwrap();
        let followed: Vec<(&str, &str)> = rep
            .followed
            .iter()
            .map(|(s, l)| (s.as_str(), l.as_str()))
            .filter(|(_, l)| l.starts_with("src/model.ts"))
            .collect();
        assert_eq!(
            followed,
            [
                ("pack-catalog", "src/model.ts:+10"),
                ("grant-once", "src/model.ts:+12"),
                ("pack-catalog", "src/model.ts:-10"),
                ("grant-once", "src/model.ts:-12"),
            ]
        );
        let cut = Cut::parse(&plan).unwrap();
        let take = |id: &str| cut.slices.iter().find(|s| s.id == id).unwrap().take.clone();
        for (id, removed, added) in [
            ("grant-once", "src/model.ts:-12", "src/model.ts:+12"),
            ("pack-catalog", "src/model.ts:-10", "src/model.ts:+10"),
        ] {
            let t = take(id);
            assert!(
                t.contains(&removed.to_string()) && t.contains(&added.to_string()),
                "{plan}"
            );
        }
        // nothing of the edit is left behind: the old line never stays beside the new one
        assert_eq!(rep.fridge_lines, ["src/audit.rs:+13-14"], "{plan}");
    }

    /// Freeze `units` with one slice, grant-once, whose name quotes `exact` in `path`, over a base
    /// that lacks the words `new`.
    fn freeze_one(
        units: &[Unit],
        path: &str,
        exact: &str,
        new: &'static [&'static str],
    ) -> (String, IntentReport) {
        let n = names(
            &[("pay.orders", path, exact)],
            &[(path, &format!("{exact}\n"))],
        );
        let records =
            crate::qual::parse(&intent("i-orders", "pay.orders", &["quality:grant-once"]));
        let base = move |w: &BTreeSet<String>| -> Result<BTreeSet<String>> {
            Ok(w.iter()
                .filter(|x| !new.contains(&x.as_str()))
                .cloned()
                .collect())
        };
        from_intents_at(
            units,
            &records,
            "main",
            None,
            &[],
            &n,
            &Default::default(),
            "wipsha",
            &base,
        )
        .unwrap()
    }

    #[test]
    fn a_reached_line_naming_what_only_the_fridge_defines_leaves_unless_it_is_not_whole() {
        // the wip edits `let packs` to call the fridge's catalog_packs, and adds a two-line call
        let wip = concat!(
            "fn grant(st: &Store) {\n",
            "    let packs = catalog_packs(st);\n",
            "    done(st);\n",
            "    let total = count(catalog_packs(st)\n",
            "        .len());\n",
            "}",
        );
        let orders = Unit {
            path: "src/orders.rs".into(),
            id: "o1".into(),
            header: "diff --git a/src/orders.rs b/src/orders.rs\n--- a/src/orders.rs\n+++ b/src/orders.rs\n"
                .into(),
            body: concat!(
                "@@ -1,4 +1,6 @@\n",
                " fn grant(st: &Store) {\n",
                "-    let packs = config_packs(st);\n",
                "+    let packs = catalog_packs(st);\n",
                "     done(st);\n",
                "+    let total = count(catalog_packs(st)\n",
                "+        .len());\n",
                " }\n",
            )
            .into(),
            whole_file: false,
        };
        // no slice names CatalogPack, so the defining line stays in the fridge
        const DEF: &str = "pub fn catalog_packs(st: &Store) -> Vec<CatalogPack> { vec![] }";
        let units = vec![orders, unit("src/catalog.rs", "c1", 1, &[DEF])];
        let (plan, rep) = freeze_one(
            &units,
            "src/orders.rs",
            wip,
            &["catalog_packs", "CatalogPack"],
        );
        // the whole line leaves with the base line it replaces: the slice keeps `config_packs`
        assert_eq!(
            rep.followed,
            [
                ("fridge".to_string(), "src/orders.rs:+2".to_string()),
                ("fridge".to_string(), "src/orders.rs:-2".to_string()),
            ]
        );
        assert_eq!(
            rep.fridge_lines,
            ["src/orders.rs:-2", "src/orders.rs:+2", "src/catalog.rs:1-1"],
            "{plan}"
        );
        let cut = Cut::parse(&plan).unwrap();
        let take = &cut
            .slices
            .iter()
            .find(|s| s.id == "grant-once")
            .unwrap()
            .take;
        assert_eq!(take, &["src/orders.rs:+4-5".to_string()], "{plan}");
        // one line of a longer call cannot leave without breaking it: left, and named in the plan
        assert_eq!(
            rep.left,
            [(
                "grant-once".to_string(),
                "src/orders.rs:+4".to_string(),
                "catalog_packs".to_string()
            )]
        );
        assert!(
            plan.contains(
                "# grant-once: left src/orders.rs:+4: it names catalog_packs, which only the fridge defines, and is not a whole line\n"
            ),
            "{plan}"
        );
    }

    #[test]
    fn a_line_that_leaves_takes_what_it_defines_and_a_slice_keeps_what_it_defines() {
        let wip = concat!(
            "pub struct Cfg {\n",
            "    pub sells: bool,\n",
            "    pub tailnet_login: Option<Login>,\n",
            "}\n",
            "fn cfg() -> Cfg {\n",
            "    Cfg {\n",
            "        sells: true,\n",
            "        tailnet_login: None,\n",
            "    }\n",
            "}",
        );
        let lines: Vec<&str> = wip.lines().collect();
        // the fridge defines Login and names the slice's `sells`, which it does not define
        let fridge = [
            "pub struct Login(TailnetId);",
            "fn show(t: TailnetId, c: &Cfg) -> bool { c.sells }",
        ];
        let units = vec![
            unit("src/config.rs", "c1", 1, &lines),
            unit("src/tailnet.rs", "t1", 1, &fridge),
        ];
        let (plan, rep) = freeze_one(
            &units,
            "src/config.rs",
            wip,
            &["sells", "tailnet_login", "Login", "TailnetId"],
        );
        // the field leaves for naming Login; its use leaves after it, the field being the fridge's
        assert_eq!(
            rep.followed,
            [
                ("fridge".to_string(), "src/config.rs:+3".to_string()),
                ("fridge".to_string(), "src/config.rs:+8".to_string()),
            ]
        );
        let cut = Cut::parse(&plan).unwrap();
        let take = &cut
            .slices
            .iter()
            .find(|s| s.id == "grant-once")
            .unwrap()
            .take;
        assert_eq!(
            take,
            &[
                "src/config.rs:+1-2".to_string(),
                "src/config.rs:+4-7".to_string(),
                "src/config.rs:+9-10".to_string()
            ],
            "{plan}"
        );
        assert!(rep.left.is_empty());
    }

    #[test]
    fn with_no_new_words_every_unreached_line_stays_in_the_fridge() {
        let records = pay_records(&["quality:pack-catalog", "after:grant-once"]);
        let n = pay_names();
        let all = |w: &BTreeSet<String>| -> Result<BTreeSet<String>> { Ok(w.clone()) };
        let (_, rep) = from_intents_at(
            &pay_units(),
            &records,
            "main",
            None,
            &[],
            &n,
            &Default::default(),
            "wipsha",
            &all,
        )
        .unwrap();
        assert!(rep.followed.is_empty());
        assert_eq!(
            rep.fridge_lines,
            ["src/audit.rs:10-14", "src/audit.rs:30-31"]
        );
    }

    #[test]
    fn a_reached_line_calling_a_later_slices_new_fn_waits_for_that_slice() {
        const BUY: &str = "fn buy() { let packs = catalog_packs(st); }";
        const DEF: &str = "pub fn catalog_packs(st: &Store) -> Vec<Pack> { vec![] }";
        let n = names(
            &[
                ("pay.orders", "src/orders.rs", ORDERS),
                ("pay.buy", "src/orders.rs", BUY),
                ("pay.catalog", "src/catalog.rs", DEF),
            ],
            &[
                ("src/orders.rs", &format!("{ORDERS}\n\n\n\n{BUY}\n")),
                ("src/catalog.rs", &format!("{DEF}\n")),
            ],
        );
        let records = crate::qual::parse(
            &[
                intent("i-orders", "pay.orders", &["quality:grant-once"]),
                intent("i-buy", "pay.buy", &["quality:grant-once"]),
                intent(
                    "i-catalog",
                    "pay.catalog",
                    &["quality:pack-catalog", "after:grant-once"],
                ),
            ]
            .join("\n"),
        );
        let units = vec![
            unit("src/orders.rs", "o1", 1, &[ORDERS]),
            unit("src/orders.rs", "o2", 5, &[BUY]),
            unit("src/catalog.rs", "c1", 1, &[DEF]),
        ];
        let new = |w: &BTreeSet<String>| -> Result<BTreeSet<String>> {
            Ok(w.iter()
                .filter(|x| !["AdminRefund", "catalog_packs"].contains(&x.as_str()))
                .cloned()
                .collect())
        };
        let (plan, rep) = from_intents_at(
            &units,
            &records,
            "main",
            None,
            &[],
            &n,
            &Default::default(),
            "wipsha",
            &new,
        )
        .unwrap();
        // grant-once's selector reaches the call, but pack-catalog defines what it calls
        assert_eq!(
            rep.followed,
            [("pack-catalog".to_string(), "src/orders.rs:+5".to_string())]
        );
        let cut = Cut::parse(&plan).unwrap();
        let take = |id: &str| cut.slices.iter().find(|s| s.id == id).unwrap().take.clone();
        assert!(take("pack-catalog").contains(&"src/orders.rs#o2".to_string()), "{plan}");
        assert!(!take("grant-once").contains(&"src/orders.rs#o2".to_string()), "{plan}");
        // the defining line stays where its selector put it: its one hunk is the whole file
        assert!(take("pack-catalog").contains(&"src/catalog.rs".to_string()), "{plan}");
    }

    #[test]
    fn a_reached_sql_line_stays_when_a_later_slice_only_names_its_column_or_quotes_it() {
        // the clax pay stack: grant-once creates payment_events.event_id and writes an audit kind
        // in a SQL string; stripe-only adds `fn refund`, admin-read-only a `pub event_id` field
        const COL: &str = "event_id TEXT NOT NULL CHECK (event_id <> ''),";
        const KEY: &str = "PRIMARY KEY (provider, event_id)";
        const CREDIT: &str = "let kind = \"admin.refund\";";
        const REFUND: &str = "pub fn refund() {}";
        const FIELD: &str = "pub event_id: String,";
        let n = names(
            &[
                ("pay.col", "src/migrations.rs", COL),
                ("pay.key", "src/migrations.rs", KEY),
                ("pay.credit", "src/credits.rs", CREDIT),
                ("pay.refund", "src/refund.rs", REFUND),
                ("pay.field", "src/admin.rs", FIELD),
            ],
            &[
                ("src/migrations.rs", &format!("{COL}\n\n\n\n{KEY}\n")),
                ("src/credits.rs", &format!("{CREDIT}\n")),
                ("src/refund.rs", &format!("{REFUND}\n")),
                ("src/admin.rs", &format!("{FIELD}\n")),
            ],
        );
        let records = crate::qual::parse(
            &[
                intent("i-col", "pay.col", &["quality:grant-once"]),
                intent("i-key", "pay.key", &["quality:grant-once"]),
                intent("i-credit", "pay.credit", &["quality:grant-once"]),
                intent(
                    "i-refund",
                    "pay.refund",
                    &["quality:stripe-only", "after:grant-once"],
                ),
                intent(
                    "i-field",
                    "pay.field",
                    &["quality:admin-read-only", "after:stripe-only"],
                ),
            ]
            .join("\n"),
        );
        let units = vec![
            unit("src/migrations.rs", "m1", 1, &[COL]),
            unit("src/migrations.rs", "m2", 5, &[KEY]),
            unit("src/credits.rs", "c1", 1, &[CREDIT]),
            unit("src/refund.rs", "r1", 1, &[REFUND]),
            unit("src/admin.rs", "a1", 1, &[FIELD]),
        ];
        let new = |w: &BTreeSet<String>| -> Result<BTreeSet<String>> {
            Ok(w.iter()
                .filter(|x| !["event_id", "refund", "provider"].contains(&x.as_str()))
                .cloned()
                .collect())
        };
        let (plan, rep) = from_intents_at(
            &units,
            &records,
            "main",
            None,
            &[],
            &n,
            &Default::default(),
            "wipsha",
            &new,
        )
        .unwrap();
        assert!(rep.followed.is_empty(), "{:?}", rep.followed);
        let cut = Cut::parse(&plan).unwrap();
        let has = |id: &str, path: &str| {
            let s = cut.slices.iter().find(|s| s.id == id).unwrap();
            s.take.iter().any(|t| t.starts_with(path))
        };
        for path in ["src/migrations.rs", "src/credits.rs"] {
            assert!(has("grant-once", path), "{plan}");
            assert!(!has("stripe-only", path), "{plan}");
            assert!(!has("admin-read-only", path), "{plan}");
        }
        assert_eq!(defines(COL), ["event_id"]);
        assert!(defines(KEY).is_empty());
        assert_eq!(unquoted(CREDIT), "let kind =  ;");
    }

    #[test]
    fn a_line_defining_a_name_is_read_past_if_not_exists() {
        assert_eq!(defines("pub fn catalog_packs(st: &Store)"), ["catalog_packs"]);
        assert_eq!(
            defines("CREATE TABLE IF NOT EXISTS catalog_packs ("),
            ["catalog_packs"]
        );
        assert_eq!(defines("export type Week = { n: number }"), ["Week"]);
        assert!(defines("let packs = catalog_packs(st)?;").is_empty());
    }

    #[test]
    fn a_line_two_quals_select_refuses_the_freeze_naming_both() {
        let records = crate::qual::parse(
            &[
                intent("i-orders", "pay.orders", &["quality:grant-once"]),
                intent(
                    "i-again",
                    "pay.orders",
                    &["quality:stripe-only", "after:grant-once"],
                ),
            ]
            .join("\n"),
        );
        let e = format!("{:#}", freeze(&pay_units(), &records).unwrap_err());
        assert!(
            e.contains("pay.orders: cited by grant-once and stripe-only"),
            "{e}"
        );
    }
}
