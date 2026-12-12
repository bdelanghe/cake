//! Resolving selectors to changed lines, and the cake invariant.
//!
//! The atom a plan owns is a changed line ([`crate::diff::lines`]): one removed line, named by its
//! base line number, or one added line, named by its wip line number. A unit with no lines of its
//! own (binary, rename-only, mode-only, an empty file, a submodule) is one atom.

use std::collections::BTreeMap;

use crate::cut::Cut;
use crate::diff::{Line, Unit, lines};
use crate::selector::Selection;

/// How strongly a selector claims a line: a hunk id (or a line selector) beats an exact path beats
/// a glob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Strength {
    Glob = 1,
    Path = 2,
    Hunk = 3,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    /// No slice and not the fridge claims these changed lines of the unit `path#id`. `lines`
    /// names them as `path:-N` / `path:+N` selectors when they are only some of its lines; it is
    /// empty when they are all of them (or the unit is one atom), and `path#id` names them.
    Unassigned {
        path: String,
        id: String,
        lines: Vec<String>,
    },
    /// Two owners claim these changed lines of `path#id` with the same strength (`lines` as for
    /// `Unassigned`).
    Contested {
        path: String,
        id: String,
        owners: Vec<String>,
        lines: Vec<String>,
    },
    /// A slice's `base` is not an earlier slice.
    BadBase { slice: String, base: String },
    /// A `path#id` (or `path:+N`, `path:-N`) selector names nothing the diff has.
    VanishedHunk { owner: String, selector: String },
    /// A slice's `outcome` has more words than `[meta] title_words` allows.
    TitleOverBudget {
        slice: String,
        words: usize,
        budget: usize,
    },
    /// A slice claims what no slice may serve ([`Cut::never`]): `never` is the selector, `why`
    /// the reason when it is not the plan's own `[fridge] never`.
    NeverServed {
        slice: String,
        path: String,
        id: String,
        never: String,
        why: Option<&'static str>,
    },
    /// A slice `selects` a named selector the cut carries no selection of: it was not resolved
    /// ([`crate::selector::attached`]) before the plan was.
    UnresolvedSelector { slice: String, selector: String },
}

/// The lines of `path#id` a problem names: `path:-N path:+N in path#id`, or `path#id` for all of
/// them.
fn at(path: &str, id: &str, lines: &[String]) -> String {
    if lines.is_empty() {
        format!("{path}#{id}")
    } else {
        format!("{} in {path}#{id}", lines.join(" "))
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Unassigned { path, id, lines } => {
                write!(f, "unassigned: {}", at(path, id, lines))
            }
            Problem::Contested {
                path,
                id,
                owners,
                lines,
            } => {
                write!(
                    f,
                    "contested: {} claimed by {}",
                    at(path, id, lines),
                    owners.join(", ")
                )
            }
            Problem::BadBase { slice, base } => {
                write!(f, "{slice}: base {base} is not an earlier slice")
            }
            Problem::VanishedHunk { owner, selector } => {
                write!(
                    f,
                    "{owner}: {} selector {selector} matches nothing in the diff",
                    if selector.contains('#') {
                        "hunk"
                    } else {
                        "line"
                    }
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
                why: None,
            } => write!(
                f,
                "{slice}: carries {path}#{id}, which no slice may serve ([fridge] never: {never})"
            ),
            Problem::NeverServed {
                slice,
                path,
                id,
                never,
                why: Some(why),
            } => write!(
                f,
                "{slice}: carries {path}#{id}, which no slice may serve: {why} ({never})"
            ),
            Problem::UnresolvedSelector { slice, selector } => write!(
                f,
                "{slice}: selector {selector} was not resolved over the diff ({}/{selector}.toml)",
                crate::selector::DIR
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

/// A line selector: `path:+N`, `path:+N-M` (added lines, by wip line number) or `path:-N`,
/// `path:-N-M` (removed lines, by base line number) -> (path, added, N, M).
pub(crate) fn line_selector(s: &str) -> Option<(&str, bool, usize, usize)> {
    let (path, r) = s.rsplit_once(':')?;
    let (added, r) = match r.as_bytes().first()? {
        b'+' => (true, &r[1..]),
        b'-' => (false, &r[1..]),
        _ => return None,
    };
    let (from, to) = r.split_once('-').unwrap_or((r, r));
    let num = |x: &str| -> Option<usize> {
        x.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| x.parse().ok())
            .flatten()
            .filter(|&n| n > 0)
    };
    let (from, to) = (num(from)?, num(to)?);
    (!path.is_empty() && from <= to).then_some((path, added, from, to))
}

/// The kinds of selector a slice is cut by (Bobby 2026-12-12: "we should see if the cake was built
/// from semantic selectors. it shold be"), in this order: `semantic` (a named selector, `selects`),
/// `text` (`path~text`), `hunk` (`path#id`), `lines` (`path:+N-M`), `path`, `glob`. Each `take`
/// entry is read as [`claim`] reads it. A slice is fully semantic when `semantic` is its only kind.
pub fn selector_kinds(take: &[String], selects: &[String]) -> Vec<&'static str> {
    const ORDER: [&str; 6] = ["semantic", "text", "hunk", "lines", "path", "glob"];
    let kind = |s: &str| {
        if s.contains('~') {
            "text"
        } else if s.contains('#') {
            "hunk"
        } else if line_selector(s).is_some() {
            "lines"
        } else if s.contains('*') {
            "glob"
        } else {
            "path"
        }
    };
    let mut kinds: Vec<&'static str> = take.iter().map(|s| kind(s)).collect();
    if !selects.is_empty() {
        kinds.push("semantic");
    }
    kinds.sort_by_key(|k| ORDER.iter().position(|o| o == k));
    kinds.dedup();
    kinds
}

/// Whether `selector` claims `line` of `u` (`None`: `u` is one atom), and how strongly. `path#id`
/// is every line of one hunk; `path~text` every line of each hunk of `path` whose changed lines
/// contain `text`; `path:+N[-M]` the added lines with those wip line numbers and `path:-N[-M]` the
/// removed lines with those base line numbers (ranked as a hunk); a path is the file; a pattern
/// with `*` a glob.
fn claim(selector: &str, u: &Unit, line: Option<&Line>) -> Option<Strength> {
    if let Some((p, text)) = selector.split_once('~') {
        // the path first: reading a unit of another file is all cost
        let changed = p == u.path
            && u.body
                .lines()
                .filter(|l| l.starts_with('+') || l.starts_with('-'))
                .any(|l| l.contains(text));
        return changed.then_some(Strength::Hunk);
    }
    if let Some((p, id)) = selector.split_once('#') {
        return (p == u.path && id == u.id).then_some(Strength::Hunk);
    }
    if let Some((p, added, from, to)) = line_selector(selector) {
        return line
            .filter(|l| p == u.path && l.added == added && (from..=to).contains(&l.n))
            .map(|_| Strength::Hunk);
    }
    if selector == u.path {
        Some(Strength::Path)
    } else if selector.contains('*') && glob(selector, &u.path) {
        Some(Strength::Glob)
    } else {
        None
    }
}

/// Whether one of an owner's named selections holds `line` of `u`, ranked as a line selector. A
/// unit that is one atom (`None`) is never selected: it goes by `take`.
fn selected(sels: &[&Selection], u: &Unit, line: Option<&Line>) -> Option<Strength> {
    let l = line?;
    sels.iter()
        .any(|s| s.holds(&u.path, l))
        .then_some(Strength::Hunk)
}

/// Whether `selector` claims any of `u`.
pub fn claims(selector: &str, u: &Unit) -> bool {
    // a `path~text` selector answers for the whole unit: once, not once per changed line
    if selector.contains('~') {
        return claim(selector, u, None).is_some();
    }
    let ls = lines(u);
    if ls.is_empty() {
        claim(selector, u, None).is_some()
    } else {
        ls.iter().any(|l| claim(selector, u, Some(l)).is_some())
    }
}

/// Whether `u` is a rename out of a path `selector` names (as an exact path or a glob): its own
/// path is the new name, so [`claims`] does not see the old one, which serving `u` deletes.
pub fn renamed_out_of(selector: &str, u: &Unit) -> bool {
    let from = crate::tree::TextFile::of(u).old;
    from != u.path && (selector == from || (selector.contains('*') && glob(selector, &from)))
}

/// Lines `js` of `u` (indices into `ls`, its [`lines`]) as selectors: removed lines first, and a
/// run of consecutive line numbers as one range (`path:-N-M`, `path:+N-M`).
pub fn line_selectors(u: &Unit, ls: &[Line], js: &[usize]) -> Vec<String> {
    let mut at: Vec<(bool, usize)> = js.iter().map(|&j| (ls[j].added, ls[j].n)).collect();
    // removed lines first, each side by number
    at.sort_unstable();
    runs(at.into_iter().map(|(added, n)| (u.path.as_str(), added, n)))
}

/// Changed lines `(path, added, n)` as selectors, in the order given: lines of one path and side
/// with consecutive numbers are one range (`path:-N-M`, `path:+N-M`).
pub fn runs<'a>(lines: impl IntoIterator<Item = (&'a str, bool, usize)>) -> Vec<String> {
    let mut out: Vec<(&str, bool, usize, usize)> = vec![];
    for (path, added, n) in lines {
        match out.last_mut() {
            Some((p, a, _, to)) if *p == path && *a == added && *to + 1 == n => *to = n,
            _ => out.push((path, added, n, n)),
        }
    }
    out.into_iter()
        .map(|(path, added, from, to)| {
            let sign = if added { '+' } else { '-' };
            if from == to {
                format!("{path}:{sign}{from}")
            } else {
                format!("{path}:{sign}{from}-{to}")
            }
        })
        .collect()
}

/// Who owns what: each owner (a slice id or `fridge`) with the units it holds lines of, in diff
/// order. It reads as that map (owner -> units). A unit whose changed lines are split among owners
/// is held by each of them, and [`Owned::split`] gives the owner of each of its lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Owned {
    units: BTreeMap<String, Vec<usize>>,
    split: BTreeMap<usize, Vec<String>>,
}

impl Owned {
    /// The owner of each changed line of unit `i` (in [`lines`] order), when they are not all
    /// one owner's.
    pub fn split(&self, i: usize) -> Option<&[String]> {
        self.split.get(&i).map(Vec::as_slice)
    }

    /// The lines of unit `i` (which is `u`) that `owner` holds, as `path:-N` / `path:+N`
    /// selectors; empty when one owner holds all of it.
    pub fn lines_held(&self, u: &Unit, i: usize, owner: &str) -> Vec<String> {
        match self.split.get(&i) {
            None => vec![],
            Some(os) => {
                let js: Vec<usize> = (0..os.len()).filter(|&j| os[j] == owner).collect();
                line_selectors(u, &lines(u), &js)
            }
        }
    }

    /// What `owner` holds of unit `i` (which is `u`): `path#id` for all of it, else its lines.
    pub fn held(&self, u: &Unit, i: usize, owner: &str) -> String {
        let ls = self.lines_held(u, i, owner);
        if ls.is_empty() {
            format!("{}#{}", u.path, u.id)
        } else {
            ls.join(" ")
        }
    }
}

impl std::ops::Deref for Owned {
    type Target = BTreeMap<String, Vec<usize>>;
    fn deref(&self) -> &Self::Target {
        &self.units
    }
}

/// Every unit whole, owner -> units.
impl From<BTreeMap<String, Vec<usize>>> for Owned {
    fn from(units: BTreeMap<String, Vec<usize>>) -> Self {
        Owned {
            units,
            split: BTreeMap::new(),
        }
    }
}

/// Who owns each changed line, or every problem found.
pub fn resolve(units: &[Unit], cut: &Cut) -> Result<Owned, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for s in &cut.slices {
        // a base is an earlier slice, or the trunk (an independent slice, its own PR on the trunk)
        if let Some(b) = &s.base
            && !seen.contains(&b.as_str())
            && !cut.is_trunk(b)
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
    for s in &cut.slices {
        for name in &s.selects {
            if !cut.selections.contains_key(name) {
                problems.push(Problem::UnresolvedSelector {
                    slice: s.id.clone(),
                    selector: name.clone(),
                });
            }
        }
    }
    // each owner's `take` and the selections of the named selectors it `selects` (the fridge none)
    let owners: Vec<(&str, &Vec<String>, Vec<&Selection>)> = cut
        .slices
        .iter()
        .map(|s| {
            let sels = s
                .selects
                .iter()
                .filter_map(|n| cut.selections.get(n))
                .collect();
            (s.id.as_str(), &s.take, sels)
        })
        .chain(std::iter::once(("fridge", &cut.fridge.take, vec![])))
        .collect();
    for (owner, takes, _) in &owners {
        for t in takes.iter() {
            if (t.contains('#') || line_selector(t).is_some())
                && !units.iter().any(|u| claims(t, u))
            {
                problems.push(Problem::VanishedHunk {
                    owner: owner.to_string(),
                    selector: t.clone(),
                });
            }
        }
    }
    let nevers = cut.never();
    let mut out = Owned::default();
    for (i, u) in units.iter().enumerate() {
        // a rename out of a built-in never class is that class's too: serving it deletes the old
        // path upstream
        let renamed = nevers
            .iter()
            .find(|(n, why)| why.is_some() && renamed_out_of(n, u));
        let ls = lines(u);
        // the atoms: each changed line, or the unit itself when it is one
        let atoms: Vec<Option<&Line>> = if ls.is_empty() {
            vec![None]
        } else {
            ls.iter().map(Some).collect()
        };
        let mut own: Vec<&str> = Vec::with_capacity(atoms.len());
        let mut unassigned: Vec<usize> = vec![];
        let mut contested: Vec<(Vec<&str>, Vec<usize>)> = vec![];
        // the slices already named for carrying what is never served, once per unit
        let mut carried: Vec<&str> = vec![];
        // a `path~text` selector claims every line of the unit or none of them, and to know which
        // it reads the whole unit: asked once per unit here, not once per changed line. Asked per
        // line, a unit of thousands of lines (a wip far behind its base) cost its length squared
        // for every such selector in the plan, minutes in a debug build.
        let by_text: std::collections::HashSet<&str> = owners
            .iter()
            .flat_map(|(_, takes, _)| takes.iter())
            .chain(cut.fridge.never.iter())
            .map(String::as_str)
            .filter(|t| t.contains('~') && claim(t, u, None).is_some())
            .collect();
        let claim = |t: &str, u: &Unit, l: Option<&Line>| {
            if t.contains('~') {
                by_text.contains(t).then_some(Strength::Hunk)
            } else {
                claim(t, u, l)
            }
        };
        for (j, &l) in atoms.iter().enumerate() {
            // never served: the fridge's, whoever else names it; a slice that does is a problem
            if let Some((never, why)) = nevers
                .iter()
                .find(|(n, _)| claim(n, u, l).is_some())
                .or(renamed)
            {
                // a built-in class (`why`) reached only through a glob (`crates/**`) goes to the
                // fridge quietly; naming it (a path, hunk, line or `selects`) is a problem. The
                // plan's own `never` is its author's word: any claim of it is one
                let weakest = if why.is_some() {
                    Strength::Path
                } else {
                    Strength::Glob
                };
                for (owner, takes, sels) in owners.iter().filter(|(o, _, _)| *o != "fridge") {
                    let claimed = takes.iter().any(|t| claim(t, u, l) >= Some(weakest))
                        || selected(sels, u, l).is_some();
                    if !carried.contains(owner) && claimed {
                        carried.push(owner);
                        problems.push(Problem::NeverServed {
                            slice: owner.to_string(),
                            path: u.path.clone(),
                            id: u.id.clone(),
                            never: never.to_string(),
                            why: *why,
                        });
                    }
                }
                own.push("fridge");
                continue;
            }
            let mut best: Option<Strength> = None;
            let mut who: Vec<&str> = Vec::new();
            for (owner, takes, sels) in &owners {
                let s = takes
                    .iter()
                    .filter_map(|t| claim(t, u, l))
                    .chain(selected(sels, u, l))
                    .max();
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
                0 => unassigned.push(j),
                1 => {}
                _ => match contested.iter_mut().find(|(w, _)| *w == who) {
                    Some((_, js)) => js.push(j),
                    None => contested.push((who.clone(), vec![j])),
                },
            }
            own.push(who.first().copied().unwrap_or_default());
        }
        // all of a unit (or a unit that is one atom) is named by its id alone, as a hunk was
        let named = |js: &[usize]| {
            if js.len() == atoms.len() {
                vec![]
            } else {
                line_selectors(u, &ls, js)
            }
        };
        if !unassigned.is_empty() {
            problems.push(Problem::Unassigned {
                path: u.path.clone(),
                id: u.id.clone(),
                lines: named(&unassigned),
            });
        }
        for (who, js) in &contested {
            problems.push(Problem::Contested {
                path: u.path.clone(),
                id: u.id.clone(),
                owners: who.iter().map(|s| s.to_string()).collect(),
                lines: named(js),
            });
        }
        if !unassigned.is_empty() || !contested.is_empty() {
            continue;
        }
        for (k, o) in own.iter().enumerate() {
            if !own[..k].contains(o) {
                out.units.entry(o.to_string()).or_default().push(i);
            }
        }
        if own.iter().any(|o| *o != own[0]) {
            out.split
                .insert(i, own.iter().map(|o| o.to_string()).collect());
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}
