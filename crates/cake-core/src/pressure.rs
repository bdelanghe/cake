//! Pressure (docs/selectors.md, "## Pressure"; build step 3): every re-resolve compares each named
//! selector's selection with its record in the previous cake.lock.
//!
//! - **empty**: the selection holds no changed line. Red, work to do, never an error.
//! - **first**: it holds lines, and the lock has no earlier resolution to compare with (no lock, a
//!   selector new to the plan, or a lock written before records kept their `selected` lines).
//! - **grew** / **shrank**: lines it holds that the lock's record did not, and the other way.
//!   Lines are compared by path, side and text ([`crate::selector::text_key`]), never by number,
//!   so a rebase that only moves them is no change, and an edited line is one gone and one new.
//! - **vanished**: the lock's record held lines and it holds none now. Shown first.
//! - **overlap**: resolve's contest ([`Problem::Contested`]) on lines a selection holds. `ice`
//!   refuses it until one narrows; the only signal that is a failure.
//! - **crumbs**: changed lines a selecting slice holds only through `take`, and changed lines no
//!   owner claims (`cake crumbs`' lines, which `ice` refuses as before).
//!
//! A plan whose slices select nothing has no pressure.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::cut::Cut;
use crate::diff::{Line, Unit, lines};
use crate::lock::Lock;
use crate::resolve::{Problem, line_selector, resolve, runs};
use crate::selector::Record;

/// The signals, in the order they are shown: vanished first, then docs/selectors.md's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Signal {
    Vanished,
    Empty,
    First,
    Grew,
    Shrank,
    Overlap,
    Crumbs,
}

impl Signal {
    pub fn name(self) -> &'static str {
        match self {
            Signal::Vanished => "vanished",
            Signal::Empty => "empty",
            Signal::First => "first",
            Signal::Grew => "grew",
            Signal::Shrank => "shrank",
            Signal::Overlap => "overlap",
            Signal::Crumbs => "crumbs",
        }
    }

    /// Whether a PR body lists it under "what changed since the last serve".
    pub fn since(self) -> bool {
        matches!(
            self,
            Signal::Grew | Signal::Shrank | Signal::Vanished | Signal::Overlap
        )
    }
}

/// One signal about one selector of one slice (or about a slice's or the plan's crumbs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub signal: Signal,
    /// The slice; empty for the lines no owner claims.
    pub slice: String,
    /// The named selector; empty for crumbs.
    pub selector: String,
    /// How many changed lines.
    pub count: usize,
    /// The lines as selectors (`path:+N-M`): grew and overlap as the diff numbers them now,
    /// shrank and vanished as the lock numbered them; `path#id` for a unit no owner claims.
    pub lines: Vec<String>,
    /// The spans of the resolution now: the ones the new lines are in for grew, all of them for
    /// empty, first and vanished.
    pub spans: Vec<String>,
    /// overlap: the other claims on its lines, `<selector> in <slice>` or `take in <slice>`.
    pub with: Vec<String>,
    pub note: String,
}

/// One slice's rows, for `cake show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SliceRows {
    pub slice: String,
    pub rows: Vec<Row>,
}

/// Every row of a plan, sorted: by signal, then slice in plan order (lines no owner claims last),
/// then selector.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Pressure {
    pub rows: Vec<Row>,
}

const NO_WITNESS: &str = "no witness verdict: witnesses are build step 4, not built yet";
const REFUSES: &str = "ice refuses until one narrows";

/// A selected line as a record keeps it (`<key> path:+N`): (path, added, n, key).
type Entry = (String, bool, usize, String);

/// A record's `selected` lines; `None` when it has none (a lock written before them) or one does
/// not parse.
fn entries(r: &Record) -> Option<Vec<Entry>> {
    r.selected
        .as_ref()?
        .iter()
        .map(|x| {
            let (key, at) = x.split_once(' ')?;
            let (path, added, n, to) = line_selector(at)?;
            (n == to).then(|| (path.to_string(), added, n, key.to_string()))
        })
        .collect()
}

fn named(es: &[&Entry]) -> Vec<String> {
    runs(es.iter().map(|(p, a, n, _)| (p.as_str(), *a, *n)))
}

/// `of` less `minus`, as multisets of (path, side, key), matched in order.
fn less<'a>(of: &'a [Entry], minus: &[Entry]) -> Vec<&'a Entry> {
    let mut pool: BTreeMap<(&str, bool, &str), usize> = BTreeMap::new();
    for (p, a, _, k) in minus {
        *pool.entry((p.as_str(), *a, k.as_str())).or_default() += 1;
    }
    of.iter()
        .filter(|(p, a, _, k)| match pool.get_mut(&(p.as_str(), *a, k.as_str())) {
            Some(c) if *c > 0 => {
                *c -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// What changed in one selector's resolution (`now`, selected by `slice`) against the lock's
/// record of it (`prev`). With no earlier resolution to compare with, only empty or first.
pub fn changes(slice: &str, now: &Record, prev: Option<&Record>) -> Vec<Row> {
    let row = |signal: Signal, count: usize, lines: Vec<String>, spans: Vec<String>| Row {
        signal,
        slice: slice.to_string(),
        selector: now.name.clone(),
        count,
        lines,
        spans,
        with: vec![],
        note: if signal == Signal::Shrank {
            NO_WITNESS.to_string()
        } else {
            String::new()
        },
    };
    let was = prev.and_then(entries);
    if now.lines == 0 {
        return match was {
            Some(w) if !w.is_empty() => {
                let all: Vec<&Entry> = w.iter().collect();
                vec![row(Signal::Vanished, w.len(), named(&all), now.spans.clone())]
            }
            _ => vec![row(Signal::Empty, 0, vec![], now.spans.clone())],
        };
    }
    let (Some(cur), Some(was)) = (entries(now), was) else {
        let lines = entries(now)
            .map(|c| named(&c.iter().collect::<Vec<_>>()))
            .unwrap_or_default();
        return vec![row(Signal::First, now.lines, lines, now.spans.clone())];
    };
    let mut out = vec![];
    let grew = less(&cur, &was);
    if !grew.is_empty() {
        let spans = now
            .spans
            .iter()
            .filter(|s| {
                line_selector(s).is_some_and(|(p, a, from, to)| {
                    grew.iter()
                        .any(|(gp, ga, n, _)| gp == p && *ga == a && (from..=to).contains(n))
                })
            })
            .cloned()
            .collect();
        out.push(row(Signal::Grew, grew.len(), named(&grew), spans));
    }
    let shrank = less(&was, &cur);
    if !shrank.is_empty() {
        out.push(row(Signal::Shrank, shrank.len(), named(&shrank), vec![]));
    }
    out
}

/// The pressure of a plan whose selections are attached ([`crate::selector::attached`]) over the
/// diff `us`, against `prev` (the lock as it was before this resolve).
pub fn of(us: &[Unit], cut: &Cut, prev: Option<&Lock>) -> Pressure {
    if cut.slices.iter().all(|s| s.selects.is_empty()) {
        return Pressure::default();
    }
    let mut rows = vec![];
    for s in &cut.slices {
        for name in &s.selects {
            // one not resolved is resolve's problem, not pressure
            let Some(sel) = cut.selections.get(name) else {
                continue;
            };
            let was = prev.and_then(|l| l.selectors.iter().find(|r| &r.name == name));
            rows.extend(changes(&s.id, &sel.resolution, was));
        }
    }
    match resolve(us, cut) {
        Err(problems) => {
            rows.extend(overlaps(us, cut, &problems));
            rows.extend(no_owner(us, &problems));
        }
        Ok(owned) => {
            // the slice holding each changed line, and whether one of its selections does
            let mut whole: BTreeMap<usize, &str> = BTreeMap::new();
            for (o, is) in owned.iter() {
                for &i in is {
                    if owned.split(i).is_none() {
                        whole.insert(i, o);
                    }
                }
            }
            let mut crumbs: BTreeMap<&str, Vec<(&str, bool, usize)>> = BTreeMap::new();
            for (i, u) in us.iter().enumerate() {
                // a unit that is one atom (binary, rename, mode) goes by take: no selector holds it
                for (j, l) in lines(u).iter().enumerate() {
                    let o = match owned.split(i) {
                        Some(os) => os[j].as_str(),
                        None => match whole.get(&i) {
                            Some(&o) => o,
                            None => continue,
                        },
                    };
                    let Some(s) = cut.slices.iter().find(|s| s.id == o) else {
                        continue;
                    };
                    let held = s
                        .selects
                        .iter()
                        .filter_map(|n| cut.selections.get(n))
                        .any(|sel| sel.holds(&u.path, l));
                    if !s.selects.is_empty() && !held {
                        crumbs
                            .entry(s.id.as_str())
                            .or_default()
                            .push((u.path.as_str(), l.added, l.n));
                    }
                }
            }
            for (slice, ls) in crumbs {
                rows.push(Row {
                    signal: Signal::Crumbs,
                    slice: slice.to_string(),
                    selector: String::new(),
                    count: ls.len(),
                    lines: runs(ls),
                    spans: vec![],
                    with: vec![],
                    note: String::new(),
                });
            }
        }
    }
    let at = |slice: &str| {
        cut.slices
            .iter()
            .position(|s| s.id == slice)
            .unwrap_or(usize::MAX)
    };
    rows.sort_by(|a, b| {
        (a.signal, at(&a.slice), &a.selector).cmp(&(b.signal, at(&b.slice), &b.selector))
    });
    Pressure { rows }
}

/// The lines of unit `u` a problem names (`lines` as [`Problem`] has them: empty for all).
fn named_lines<'u>(u: &Unit, ls: &'u [Line], lines: &[String]) -> Vec<&'u Line> {
    ls.iter()
        .filter(|l| {
            lines.is_empty()
                || lines.iter().any(|x| {
                    line_selector(x).is_some_and(|(p, a, from, to)| {
                        p == u.path && a == l.added && (from..=to).contains(&l.n)
                    })
                })
        })
        .collect()
}

/// Overlap: each contest on lines a selection holds, a row per slice and selector.
fn overlaps(us: &[Unit], cut: &Cut, problems: &[Problem]) -> Vec<Row> {
    // (slice, selector) -> (lines, other claims), in diff order
    let mut acc: BTreeMap<(String, String), (Vec<(String, bool, usize)>, Vec<String>)> =
        BTreeMap::new();
    for p in problems {
        let Problem::Contested {
            path,
            id,
            owners,
            lines: which,
        } = p
        else {
            continue;
        };
        let Some(u) = us.iter().find(|u| &u.path == path && &u.id == id) else {
            continue;
        };
        let ls = lines(u);
        let contested = named_lines(u, &ls, which);
        // an owner's selections that hold any of the contested lines
        let holders = |owner: &str| -> Vec<&str> {
            cut.slices
                .iter()
                .find(|s| s.id == owner)
                .map(|s| {
                    s.selects
                        .iter()
                        .filter(|n| {
                            cut.selections
                                .get(*n)
                                .is_some_and(|sel| contested.iter().any(|l| sel.holds(path, l)))
                        })
                        .map(String::as_str)
                        .collect()
                })
                .unwrap_or_default()
        };
        for o in owners {
            for name in holders(o) {
                let sel = &cut.selections[name];
                let (mine, with) = acc.entry((o.clone(), name.to_string())).or_default();
                mine.extend(
                    contested
                        .iter()
                        .filter(|l| sel.holds(path, l))
                        .map(|l| (path.clone(), l.added, l.n)),
                );
                for other in owners.iter().filter(|x| *x != o) {
                    let hs = holders(other);
                    let claims: Vec<String> = if hs.is_empty() {
                        vec![format!("take in {other}")]
                    } else {
                        hs.iter().map(|h| format!("{h} in {other}")).collect()
                    };
                    for c in claims {
                        if !with.contains(&c) {
                            with.push(c);
                        }
                    }
                }
            }
        }
    }
    acc.into_iter()
        .map(|((slice, selector), (ls, with))| Row {
            signal: Signal::Overlap,
            slice,
            selector,
            count: ls.len(),
            lines: runs(ls.iter().map(|(p, a, n)| (p.as_str(), *a, *n))),
            spans: vec![],
            with,
            note: REFUSES.to_string(),
        })
        .collect()
}

/// The lines no owner claims (`cake crumbs`), as one row.
fn no_owner(us: &[Unit], problems: &[Problem]) -> Vec<Row> {
    let (mut count, mut names) = (0, vec![]);
    for p in problems {
        let Problem::Unassigned {
            path,
            id,
            lines: which,
        } = p
        else {
            continue;
        };
        if which.is_empty() {
            let n = us
                .iter()
                .find(|u| &u.path == path && &u.id == id)
                .map_or(1, |u| lines(u).len().max(1));
            count += n;
            names.push(format!("{path}#{id}"));
        } else {
            for x in which {
                count += line_selector(x).map_or(1, |(_, _, from, to)| to - from + 1);
                names.push(x.clone());
            }
        }
    }
    if names.is_empty() {
        return vec![];
    }
    vec![Row {
        signal: Signal::Crumbs,
        slice: String::new(),
        selector: String::new(),
        count,
        lines: names,
        spans: vec![],
        with: vec![],
        note: String::new(),
    }]
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

impl Row {
    /// What the signal says, lines and spans as `code` writes them.
    fn detail_with(&self, code: &dyn Fn(&str) -> String) -> String {
        let list = |xs: &[String]| xs.iter().map(|x| code(x)).collect::<Vec<_>>().join(" ");
        let (n, lines) = (self.count, list(&self.lines));
        let them = if n == 1 { "it" } else { "them" };
        match self.signal {
            Signal::Empty => format!(
                "no changed line inside its {} yet (red: work to do)",
                plural(self.spans.len(), "span")
            ),
            Signal::First => format!(
                "{} in {}: {lines}; the lock has no earlier resolution to compare with",
                plural(n, "changed line"),
                plural(self.spans.len(), "span")
            ),
            Signal::Grew => format!(
                "+{} {lines}, in {} {}",
                plural(n, "changed line"),
                if self.spans.len() == 1 { "span" } else { "spans" },
                list(&self.spans)
            ),
            Signal::Shrank => format!(
                "-{} {lines} (as the lock numbered {them}); {}",
                plural(n, "changed line"),
                self.note
            ),
            Signal::Vanished => format!(
                "selected {} in the lock and none now: {lines} (as the lock numbered {them})",
                plural(n, "changed line")
            ),
            Signal::Overlap => format!(
                "{lines} also claimed by {}; {}",
                self.with.join(", "),
                self.note
            ),
            Signal::Crumbs if self.slice.is_empty() => {
                format!("{} no owner claims: {lines}", plural(n, "changed line"))
            }
            Signal::Crumbs => format!(
                "{} held by take, by no selector: {lines}",
                plural(n, "changed line")
            ),
        }
    }

    pub fn detail(&self) -> String {
        self.detail_with(&|x| x.to_string())
    }

    /// One line of `ice`'s table: `<signal> <selector> in <slice>: <detail>`.
    pub fn text(&self) -> String {
        let who = match (self.selector.is_empty(), self.slice.is_empty()) {
            (false, _) => format!(" {} in {}", self.selector, self.slice),
            (true, false) => format!(" in {}", self.slice),
            (true, true) => " no owner".to_string(),
        };
        format!("{}{who}: {}", self.signal.name(), self.detail())
    }

    /// One line of a slice's section in `cake show`: `<signal> <selector>: <detail>`.
    fn in_slice(&self) -> String {
        if self.selector.is_empty() {
            format!("{}: {}", self.signal.name(), self.detail())
        } else {
            format!("{} {}: {}", self.signal.name(), self.selector, self.detail())
        }
    }

    /// One bullet of a PR body.
    pub fn markdown(&self) -> String {
        let d = self.detail_with(&|x| format!("`{x}`"));
        if self.selector.is_empty() {
            format!("- **{}**: {d}", self.signal.name())
        } else {
            format!("- **{}** `{}`: {d}", self.signal.name(), self.selector)
        }
    }
}

impl Pressure {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// `ice`'s table: every row, one a line.
    pub fn table(&self) -> String {
        if self.rows.is_empty() {
            return "pressure: none\n".to_string();
        }
        let mut out = "pressure\n".to_string();
        for r in &self.rows {
            out += &format!("  {}\n", r.text());
        }
        out
    }

    /// The rows of each slice that has any, in plan order; the lines no owner claims last (slice
    /// empty).
    pub fn by_slice(&self, cut: &Cut) -> Vec<SliceRows> {
        cut.slices
            .iter()
            .map(|s| s.id.as_str())
            .chain(std::iter::once(""))
            .map(|slice| SliceRows {
                slice: slice.to_string(),
                rows: self
                    .rows
                    .iter()
                    .filter(|r| r.slice == slice)
                    .cloned()
                    .collect(),
            })
            .filter(|s| !s.rows.is_empty())
            .collect()
    }

    /// `cake show`'s section: each slice's rows under it.
    pub fn sections(&self, cut: &Cut) -> String {
        if self.rows.is_empty() {
            return "pressure: none\n".to_string();
        }
        let mut out = "pressure\n".to_string();
        for s in self.by_slice(cut) {
            out += &format!(
                "  {}\n",
                if s.slice.is_empty() {
                    "no owner"
                } else {
                    s.slice.as_str()
                }
            );
            for r in &s.rows {
                out += &format!("    {}\n", r.in_slice());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selector::text_key;

    #[test]
    fn a_line_is_compared_by_path_side_and_text_not_number() {
        let e = |at: &str, text: &str| -> Entry {
            let (p, a, n, _) = line_selector(at).unwrap();
            (p.to_string(), a, n, text_key(text))
        };
        let was = [e("a.rs:+3", "x"), e("a.rs:+4", "y"), e("a.rs:-3", "x")];
        let now = [e("a.rs:+9", "x"), e("a.rs:+10", "y"), e("a.rs:-9", "x")];
        assert!(less(&now, &was).is_empty());
        assert!(less(&was, &now).is_empty());
        // the same text on the other side, or in another file, is another line
        let now = [e("a.rs:+9", "x"), e("a.rs:+10", "y"), e("b.rs:-9", "x")];
        assert_eq!(less(&now, &was), [&now[2]]);
        assert_eq!(less(&was, &now), [&was[2]]);
        // a repeated line counts as many times as it is there
        let now = [e("a.rs:+3", "x"), e("a.rs:+4", "x"), e("a.rs:-3", "x")];
        assert_eq!(less(&now, &was), [&now[1]]);
        assert_eq!(less(&was, &now), [&was[1]]);
    }
}
