//! `cake deps`: what a slice needs from a later one. Two Rust shapes, read from the hunks' added
//! lines (lexically, no parser):
//!
//! - **use before definition**: a hunk uses a name that a LATER owner's hunk defines as an item
//!   (`fn`, `struct`, `enum`, `trait`, `type`, `const`, `static`, `mod`, `macro_rules!`), and the
//!   base tree never mentions that name. Only a name new in the wip counts, so a common word that
//!   already exists in the base is never a dependency.
//! - **a new field without its initializers**: a hunk adds `pub NAME: T` to `struct S` (new to
//!   that file), and a LATER owner's hunk adds `NAME: …` inside an `S { … }` literal. The slice
//!   that adds the field does not build without them (toolpath's `Turn.provider`, 2026-10-28).
//!
//! The fridge counts as later: it is never served, so a slice cannot rely on it. Each dependency
//! names the move that fixes it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::diff::Unit;
use crate::tree::git;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dep {
    /// `use` or `field`
    pub kind: String,
    pub name: String,
    /// the owner that needs it, and its hunk
    pub needs: String,
    pub needs_hunk: String,
    /// the later owner that has it, and its hunk
    pub has: String,
    pub has_hunk: String,
    /// the `cake move` that fixes it
    pub fix: String,
}

impl std::fmt::Display for Dep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind.as_str() {
            "use" => write!(
                f,
                "{}: {} uses `{}`, defined later in {} ({}); fix: {}",
                self.needs, self.needs_hunk, self.name, self.has, self.has_hunk, self.fix
            ),
            _ => write!(
                f,
                "{}: {} adds field `{}`; its initializer {} is later, in {}; fix: {}",
                self.needs, self.needs_hunk, self.name, self.has_hunk, self.has, self.fix
            ),
        }
    }
}

const ITEMS: &[&str] = &[
    "fn", "struct", "enum", "trait", "type", "const", "static", "mod", "union",
];

fn added(u: &Unit) -> impl Iterator<Item = &str> {
    u.body
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
        .map(|l| &l[1..])
}

fn ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// The identifiers of a line (strings and comments are not skipped: a false dependency names a
/// move a human can decline; a missed one is a broken build).
fn idents(line: &str) -> Vec<&str> {
    let mut out = vec![];
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if ident_start(b[i] as char)
            && (i == 0 || !(b[i - 1] as char).is_ascii_alphanumeric() && b[i - 1] != b'_')
        {
            let s = i;
            while i < b.len() && ((b[i] as char).is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(&line[s..i]);
        } else {
            i += 1;
        }
    }
    out
}

/// The item a line defines: `pub(crate) async fn name(` → name.
fn item_def(line: &str) -> Option<&str> {
    let w = idents(line);
    let i = w.iter().position(|t| ITEMS.contains(t)).or_else(|| {
        // macro_rules! name
        w.iter().position(|t| *t == "macro_rules")
    })?;
    // only modifiers may come before the keyword
    if !w[..i].iter().all(|t| {
        matches!(
            *t,
            "pub"
                | "crate"
                | "super"
                | "in"
                | "self"
                | "async"
                | "unsafe"
                | "extern"
                | "const"
                | "default"
        )
    }) {
        return None;
    }
    w.get(i + 1).copied().filter(|n| n.len() > 1)
}

/// `pub NAME: T` (a public field) → NAME.
fn pub_field(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let rest = t.strip_prefix("pub ")?.trim_start();
    let rest = rest
        .strip_prefix("(crate)")
        .map(str::trim_start)
        .unwrap_or(rest);
    let (name, after) = rest.split_once(':')?;
    let name = name.trim();
    (!after.starts_with(':') && idents(name) == [name] && !ITEMS.contains(&name)).then_some(name)
}

/// `NAME: expr` (a field initializer, not `pub`, not a `let`) → NAME.
fn init_field(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let (name, after) = t.split_once(':')?;
    let name = name.trim();
    (!after.starts_with(':')
        && idents(name) == [name]
        && !matches!(
            name,
            "pub" | "let" | "match" | "if" | "else" | "return" | "where"
        ))
    .then_some(name)
}

/// The crate a path is in: what comes before its `src/`, `tests/`, `benches/` or `examples/`.
pub(crate) fn crate_of(path: &str) -> &str {
    ["src/", "tests/", "benches/", "examples/"]
        .iter()
        .filter_map(|d| {
            if path.starts_with(d) {
                Some(0)
            } else {
                path.find(&format!("/{d}")).map(|i| i + 1)
            }
        })
        .min()
        .map_or(path, |i| &path[..i])
}

/// The new-file line where the hunk's added lines start (`@@ -a,b +c,d @@` → c).
fn new_start(u: &Unit) -> Option<usize> {
    let h = u.body.lines().next()?;
    let plus = h.split_whitespace().find(|w| w.starts_with('+'))?;
    plus[1..].split(',').next()?.parse().ok()
}

/// The name of the struct literal or struct definition that encloses line `at` (0-based) of
/// `text`: walking up, the first line with an unmatched `{` and the identifier before it.
fn enclosing(text: &[&str], at: usize) -> Option<(String, usize)> {
    let mut depth = 0i64;
    for i in (0..at).rev() {
        let l = text[i];
        for c in l.chars().rev() {
            match c {
                '}' => depth += 1,
                '{' if depth == 0 => {
                    let before = &l[..l.rfind('{')?];
                    let ids = idents(before);
                    return ids.last().map(|s| (s.to_string(), i));
                }
                '{' => depth -= 1,
                _ => {}
            }
        }
    }
    None
}

/// The dependencies of a resolved cake: `owner_of[i]` names unit i's owner and `names[i]` its
/// selector (`path#id`, or `path:+N-M` for one owner's lines of a split hunk), `sees(user, has)`
/// says whether `has`'s hunks are in `user`'s tree ([`crate::cut::Cut::sees`]: the owner itself,
/// the slices it stands on; the fridge sees everything).
pub fn deps(
    repo: &Path,
    base: &str,
    wip: &str,
    units: &[Unit],
    owner_of: &[String],
    names: &[String],
    sees: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<Dep>> {
    let sel = |i: usize| names[i].clone();
    let mut out = vec![];
    // use before definition
    let mut defs: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, u) in units.iter().enumerate() {
        // an item another file can reach: in a crate's src/, never a test, bench or example
        if !u.path.ends_with(".rs") || !u.path.contains("src/") {
            continue;
        }
        for l in added(u) {
            if let Some(n) = item_def(l) {
                defs.entry(n).or_default().push(i);
            }
        }
    }
    let mut in_base: BTreeMap<String, bool> = BTreeMap::new();
    let mut known = |name: &str| -> bool {
        *in_base.entry(name.to_string()).or_insert_with(|| {
            git(
                repo,
                &["grep", "-q", "-w", "-F", "-e", name, base],
                &[],
                None,
            )
            .is_ok()
        })
    };
    for (i, u) in units.iter().enumerate() {
        if owner_of[i] == "fridge" || !u.path.ends_with(".rs") {
            continue;
        }
        let mut seen: Vec<&str> = vec![];
        for l in added(u) {
            for n in idents(l) {
                if seen.contains(&n) {
                    continue;
                }
                seen.push(n);
                let Some(ds) = defs.get(n) else { continue };
                // only a definition in the same crate is reachable by its bare name
                let ds: Vec<usize> = ds
                    .iter()
                    .copied()
                    .filter(|&d| crate_of(&units[d].path) == crate_of(&u.path))
                    .collect();
                if ds.is_empty() {
                    continue;
                }
                // defined in this owner or one it stands on: fine
                if ds.iter().any(|&d| sees(&owner_of[i], &owner_of[d])) {
                    continue;
                }
                if known(n) {
                    continue;
                }
                let d = ds[0];
                out.push(Dep {
                    kind: "use".into(),
                    name: n.into(),
                    needs: owner_of[i].clone(),
                    needs_hunk: sel(i),
                    has: owner_of[d].clone(),
                    has_hunk: sel(d),
                    fix: format!("cake move {} {}", sel(d), owner_of[i]),
                });
            }
        }
    }
    // a new field without its initializers
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut wip_lines = |p: &str| -> Vec<String> {
        files
            .entry(p.to_string())
            .or_insert_with(|| {
                git(repo, &["show", &format!("{wip}:{p}")], &[], None)
                    .map(|t| t.lines().map(str::to_string).collect())
                    .unwrap_or_default()
            })
            .clone()
    };
    let mut fields: Vec<(String, String, usize)> = vec![]; // (struct, field, unit)
    for (i, u) in units.iter().enumerate() {
        if owner_of[i] == "fridge" || !u.path.ends_with(".rs") {
            continue;
        }
        let Some(start) = new_start(u) else { continue };
        let text = wip_lines(&u.path);
        let lines: Vec<&str> = text.iter().map(String::as_str).collect();
        let base_file =
            git(repo, &["show", &format!("{base}:{}", u.path)], &[], None).unwrap_or_default();
        for (k, l) in added(u).enumerate() {
            let Some(f) = pub_field(l) else { continue };
            if base_file.contains(&format!("pub {f}:")) {
                continue;
            }
            let at = start + k - 1;
            if let Some((s, _)) = enclosing(&lines, at) {
                fields.push((s, f.to_string(), i));
            }
        }
    }
    for (s, f, d) in &fields {
        for (i, u) in units.iter().enumerate() {
            // an initializer in the field's own owner, or one it stands on, is in its tree
            if sees(&owner_of[*d], &owner_of[i]) || !u.path.ends_with(".rs") {
                continue;
            }
            let Some(start) = new_start(u) else { continue };
            let text = wip_lines(&u.path);
            let lines: Vec<&str> = text.iter().map(String::as_str).collect();
            let hit = added(u).enumerate().any(|(k, l)| {
                init_field(l) == Some(f.as_str())
                    && enclosing(&lines, start + k - 1)
                        // a literal this hunk itself adds carries its own fields: no dependency
                        .is_some_and(|(n, opener)| n == *s && opener + 1 < start)
            });
            if hit {
                out.push(Dep {
                    kind: "field".into(),
                    name: format!("{s}.{f}"),
                    needs: owner_of[*d].clone(),
                    needs_hunk: sel(*d),
                    has: owner_of[i].clone(),
                    has_hunk: sel(i),
                    fix: format!("cake move {} {}", sel(i), owner_of[*d]),
                });
            }
        }
    }
    Ok(out)
}
