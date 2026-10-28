//! Resolving selectors to units, and the cake invariant.

use std::collections::BTreeMap;

use crate::cut::Cut;
use crate::diff::Unit;

/// How strongly a selector claims a unit: a hunk id beats an exact path beats a glob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Strength {
    Glob = 1,
    Path = 2,
    Hunk = 3,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    /// No slice and not the fridge claims the unit.
    Unassigned { path: String, id: String },
    /// Two owners claim it with the same strength.
    Contested {
        path: String,
        id: String,
        owners: Vec<String>,
    },
    /// A slice's `base` is not an earlier slice.
    BadBase { slice: String, base: String },
    /// A `path#id` selector names a hunk the diff does not have.
    VanishedHunk { owner: String, selector: String },
    /// A slice's `outcome` has more words than `[meta] title_words` allows.
    TitleOverBudget {
        slice: String,
        words: usize,
        budget: usize,
    },
    /// A slice claims what `[fridge] never` says no slice may serve.
    NeverServed {
        slice: String,
        path: String,
        id: String,
        never: String,
    },
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Unassigned { path, id } => write!(f, "unassigned: {path}#{id}"),
            Problem::Contested { path, id, owners } => {
                write!(f, "contested: {path}#{id} claimed by {}", owners.join(", "))
            }
            Problem::BadBase { slice, base } => {
                write!(f, "{slice}: base {base} is not an earlier slice")
            }
            Problem::VanishedHunk { owner, selector } => {
                write!(
                    f,
                    "{owner}: hunk selector {selector} matches nothing in the diff"
                )
            }
            Problem::TitleOverBudget {
                slice,
                words,
                budget,
            } => write!(
                f,
                "{slice}: outcome is {words} words; the title budget is {budget} (plain words people read)"
            ),
            Problem::NeverServed {
                slice,
                path,
                id,
                never,
            } => write!(
                f,
                "{slice}: carries {path}#{id}, which no slice may serve ([fridge] never: {never})"
            ),
        }
    }
}

/// `*` matches within a path segment, `**` across segments.
pub fn glob(pattern: &str, path: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', rest)) => {
                if rest.first() == Some(&b'*') {
                    let rest = &rest[1..];
                    (0..=s.len()).any(|i| go(rest, &s[i..]))
                } else {
                    let upto = s.iter().position(|&c| c == b'/').unwrap_or(s.len());
                    (0..=upto).any(|i| go(rest, &s[i..]))
                }
            }
            Some((c, rest)) => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    go(pattern.as_bytes(), path.as_bytes())
}

/// Whether `selector` claims `u`, and how strongly. `path#id` is one hunk; `path~text` is every hunk
/// of `path` whose changed lines contain `text`; a path is the file; a pattern with `*` a glob.
fn claim(selector: &str, u: &Unit) -> Option<Strength> {
    if let Some((p, text)) = selector.split_once('~') {
        let changed = u
            .body
            .lines()
            .filter(|l| l.starts_with('+') || l.starts_with('-'))
            .any(|l| l.contains(text));
        return (p == u.path && changed).then_some(Strength::Hunk);
    }
    if let Some((p, id)) = selector.split_once('#') {
        return (p == u.path && id == u.id).then_some(Strength::Hunk);
    }
    if selector == u.path {
        Some(Strength::Path)
    } else if selector.contains('*') && glob(selector, &u.path) {
        Some(Strength::Glob)
    } else {
        None
    }
}

/// Whether `selector` claims `u` at all.
pub fn claims(selector: &str, u: &Unit) -> bool {
    claim(selector, u).is_some()
}

/// owner name -> the units it owns, or every problem found.
pub fn resolve(units: &[Unit], cut: &Cut) -> Result<BTreeMap<String, Vec<usize>>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for s in &cut.slices {
        // a base is an earlier slice, or the trunk (an independent slice, its own PR on the trunk)
        if let Some(b) = &s.base
            && !seen.contains(&b.as_str())
            && b != "main"
            && Some(b) != cut.meta.base.as_ref()
        {
            problems.push(Problem::BadBase {
                slice: s.id.clone(),
                base: b.clone(),
            });
        }
        seen.push(&s.id);
        let budget = cut.meta.title_words.unwrap_or(6);
        if let Some(o) = &s.outcome {
            let words = o.split_whitespace().count();
            if words > budget {
                problems.push(Problem::TitleOverBudget {
                    slice: s.id.clone(),
                    words,
                    budget,
                });
            }
        }
    }
    let owners: Vec<(&str, &Vec<String>)> = cut
        .slices
        .iter()
        .map(|s| (s.id.as_str(), &s.take))
        .chain(std::iter::once(("fridge", &cut.fridge.take)))
        .collect();
    for (owner, takes) in &owners {
        for t in takes.iter() {
            if t.contains('#') && !units.iter().any(|u| claim(t, u).is_some()) {
                problems.push(Problem::VanishedHunk {
                    owner: owner.to_string(),
                    selector: t.clone(),
                });
            }
        }
    }
    let mut out: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, u) in units.iter().enumerate() {
        // never served: the fridge's, whoever else names it; a slice that does is a problem
        if let Some(never) = cut.fridge.never.iter().find(|n| claim(n, u).is_some()) {
            for (owner, takes) in owners.iter().filter(|(o, _)| *o != "fridge") {
                if takes.iter().any(|t| claim(t, u).is_some()) {
                    problems.push(Problem::NeverServed {
                        slice: owner.to_string(),
                        path: u.path.clone(),
                        id: u.id.clone(),
                        never: never.clone(),
                    });
                }
            }
            out.entry("fridge".to_string()).or_default().push(i);
            continue;
        }
        let mut best: Option<Strength> = None;
        let mut who: Vec<&str> = Vec::new();
        for (owner, takes) in &owners {
            let s = takes.iter().filter_map(|t| claim(t, u)).max();
            if let Some(s) = s {
                if best.is_none_or(|b| s > b) {
                    best = Some(s);
                    who = vec![owner];
                } else if Some(s) == best {
                    who.push(owner);
                }
            }
        }
        match who.len() {
            0 => problems.push(Problem::Unassigned {
                path: u.path.clone(),
                id: u.id.clone(),
            }),
            1 => out.entry(who[0].to_string()).or_default().push(i),
            _ => problems.push(Problem::Contested {
                path: u.path.clone(),
                id: u.id.clone(),
                owners: who.iter().map(|s| s.to_string()).collect(),
            }),
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}
