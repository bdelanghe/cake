//! `plan` (draft a cut file from the wip), `show` (the whole cake: owners and their hunks) and
//! `move` (send one hunk to another owner by editing the cut file).

use anyhow::{Result, anyhow, bail};
use serde::Serialize;

use crate::cut::Cut;
use crate::diff::Unit;
use crate::resolve::resolve;

const RESERVED: [&str; 2] = ["pr", "root"];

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
            "\n[[slice]]\nid = {}\ntitle = {}\nbase = {}\ntake = [{}]\n",
            q(&id),
            q(d),
            q(trunk),
            q(&format!("{d}/**"))
        );
    }
    if !root.is_empty() {
        let take: Vec<String> = root.iter().map(|p| q(p)).collect();
        out += &format!(
            "\n[[slice]]\nid = \"pr/root\"\ntitle = \"root files\"\nbase = {}\ntake = [{}]\n",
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
    /// A purpose (its slug and intents) left with no hunk: a later intent on the same lines holds
    /// every hunk it sits on.
    pub no_hunks: Vec<(String, Vec<String>)>,
    /// An intent whose summary has no purpose word to name a slice by.
    pub unnamed: Vec<String>,
    /// (slice, name) for a `selector:<name>` tag with no `cake/selectors/<name>.toml` in the wip.
    pub undefined_selectors: Vec<(String, String)>,
    /// The hunks no intent claims, as the fridge takes them.
    pub fridge: Vec<String>,
}

/// One purpose: the intents that share a [`crate::qual::purpose_slug`], and where they and the
/// records tagged `intent:<id>` for them sit (file, wip lines, when recorded).
struct Purpose<'a> {
    id: String,
    intents: Vec<&'a crate::qual::Record>,
    sits: Vec<(&'a str, Option<(usize, usize)>, &'a str)>,
    selectors: Vec<String>,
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

/// A plan derived from the wip's intent records, for a wip with no plan file (`cake plan
/// --from-intents`, and every verb that reads the plan when none is there).
///
/// - One slice per purpose: the open `intent` records on files the diff changes, grouped by their
///   [`crate::qual::purpose_slug`], which is the slice's id (no ordinal, no number). Its title is
///   the earliest intent's summary; `cake serve` renders the PR's from the intents as for any
///   slice ([`crate::qual::for_slice`] finds them by the same slug).
/// - Its `take`: the hunks its intents sit on, and those the records tagged `intent:<id>` for one
///   of them sit on: a record with a span (`span`, or `path:42:58`) sits on the hunks whose wip
///   lines it meets, one without on its whole file. A hunk two purposes sit on is the latest
///   recorded one's. A file whose every hunk one purpose holds is taken by path. Its `selects`: the `selector:<name>`
///   tags on those records whose name is one of `selectors` (`cake/selectors/<name>.toml`).
/// - The fridge takes every hunk no intent claims.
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
) -> (String, IntentReport) {
    let nix_out = repo.is_some_and(crate::cut::is_empathic);
    let served = |p: &str| !(nix_out && crate::cut::is_empathic_nix(p));
    let changed = |p: &str| units.iter().any(|u| u.path == p);
    let mut rep = IntentReport::default();
    let mut purposes: Vec<Purpose> = vec![];
    for r in records
        .iter()
        .filter(|r| r.kind == "intent" && changed(&r.file) && served(&r.file))
    {
        let id = crate::qual::purpose_slug(&r.summary);
        if id.is_empty() {
            rep.unnamed.push(r.id.clone());
            continue;
        }
        let id = if RESERVED.contains(&id.as_str()) || id == "fridge" {
            format!("{id}-slice")
        } else {
            id
        };
        let at = match purposes.iter().position(|p| p.id == id) {
            Some(i) => i,
            None => {
                purposes.push(Purpose {
                    id,
                    intents: vec![],
                    sits: vec![],
                    selectors: vec![],
                });
                purposes.len() - 1
            }
        };
        purposes[at].intents.push(r);
    }
    for p in &mut purposes {
        let ids: Vec<String> = p.intents.iter().map(|r| r.id.clone()).collect();
        let tags: Vec<String> = ids.iter().map(|id| format!("intent:{id}")).collect();
        let mine: Vec<&crate::qual::Record> = records
            .iter()
            .filter(|r| ids.contains(&r.id) || r.tags.iter().any(|t| tags.contains(t)))
            .collect();
        for r in mine {
            if changed(&r.file) && served(&r.file) {
                p.sits
                    .push((r.file.as_str(), r.span, r.created_at.as_str()));
            }
            for name in r.tags.iter().filter_map(|t| t.strip_prefix("selector:")) {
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
    // each hunk's purpose: of the records on its file whose span meets its lines (a record with no
    // span is about the whole file), the latest recorded one's; none, and the hunk is the fridge's
    let owner: Vec<Option<usize>> = units
        .iter()
        .map(|u| {
            if !served(&u.path) {
                return None;
            }
            let lines = wip_lines(u);
            let meets = |s: &Option<(usize, usize)>| match (s, lines) {
                (None, _) | (_, None) => true,
                (Some((a, b)), Some((lo, hi))) => *a <= hi && lo <= *b,
            };
            purposes
                .iter()
                .enumerate()
                .flat_map(|(i, p)| p.sits.iter().map(move |s| (i, s)))
                .filter(|(_, (f, s, _))| *f == u.path && meets(s))
                .max_by(|(i, (_, _, a)), (j, (_, _, b))| (a, i).cmp(&(b, j)))
                .map(|(i, _)| i)
        })
        .collect();
    // what an owner takes: a file whose every served hunk it holds by path, else hunk by hunk
    let take_of = |o: Option<usize>| -> Vec<String> {
        let mut take: Vec<String> = vec![];
        for (i, u) in units.iter().enumerate() {
            if owner[i] != o || !served(&u.path) {
                continue;
            }
            let whole = units
                .iter()
                .enumerate()
                .filter(|(_, v)| v.path == u.path)
                .all(|(j, _)| owner[j] == o);
            let sel = if whole {
                u.path.clone()
            } else {
                format!("{}#{}", u.path, u.id)
            };
            if !take.contains(&sel) {
                take.push(sel);
            }
        }
        take
    };
    let list = |xs: &[String]| xs.iter().map(|x| q(x)).collect::<Vec<_>>().join(", ");
    let mut out = String::from(
        "# derived by `cake plan --from-intents` from the wip's intent records: one slice per purpose,\n# its hunks those its records sit on; a plan file, when there is one, is read instead\n",
    );
    let meta = meta_of(base, repo, base != "main");
    if !meta.is_empty() {
        out += &format!("\n[meta]\n{meta}");
    }
    for (i, p) in purposes.iter().enumerate() {
        let ids: Vec<String> = p.intents.iter().map(|r| r.id.clone()).collect();
        let take = take_of(Some(i));
        if take.is_empty() {
            rep.no_hunks.push((p.id.clone(), ids));
            continue;
        }
        out += &format!(
            "\n[[slice]]\nid = {}\ntitle = {}\nbase = {}\ntake = [{}]\n",
            q(&p.id),
            q(&p.intents[0].summary),
            q(base),
            list(&take)
        );
        if !p.selectors.is_empty() {
            out += &format!("selects = [{}]\n", list(&p.selectors));
        }
        rep.slices.push((p.id.clone(), ids));
    }
    rep.fridge = take_of(None);
    out += &format!("\n[fridge]\ntake = [{}]\n", list(&rep.fridge));
    (out, rep)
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

    #[test]
    fn each_purpose_is_a_slice_named_by_its_intent_and_unclaimed_hunks_go_to_the_fridge() {
        let units = [
            unit("crates/store/src/migrations.rs", "m1", 10, 3),
            unit("crates/store/src/migrations.rs", "m2", 80, 2),
            unit("web/BuyPage.svelte", "b1", 1, 4),
            unit("web/Other.svelte", "o1", 1, 1),
            unit("docs/usage.md", "d1", 5, 1),
            unit(".qual", "q1", 1, 1),
        ];
        let text = [
            rec(
                "int-schema",
                "crates/store/src/migrations.rs:10:12",
                "intent",
                "ClaxBot purchases and orders have a place to be recorded: migration 74",
                "2026-12-01T00:00:00Z",
                &[
                    "slice:00:clax-store-schema-72-80",
                    "selector:table:credit_orders",
                ],
            ),
            rec(
                "int-buy",
                "web/BuyPage.svelte",
                "intent",
                "feat(shell): a buy page for ClaxBot credits",
                "2026-12-02T00:00:00Z",
                &[],
            ),
            // a claim tagged for the buy page's intent brings its file along
            rec(
                "claim-1",
                "web/Other.svelte",
                "pass",
                "the banner links to it",
                "2026-12-03T00:00:00Z",
                &["intent:int-buy"],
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
        );
        let cut = Cut::parse(&plan).unwrap();
        let ids: Vec<&str> = cut.slices.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "claxbot-purchases-orders-place-recorded",
                "buy-page-claxbot-credits"
            ]
        );
        assert!(
            ids.iter().all(|i| !i.chars().any(|c| c.is_ascii_digit())),
            "{plan}"
        );
        // the schema intent spans lines 10-12: the hunk there is its, the hunk at 80 is not
        assert_eq!(cut.slices[0].take, ["crates/store/src/migrations.rs#m1"]);
        assert_eq!(cut.slices[0].selects, ["table:credit_orders"]);
        assert_eq!(
            cut.slices[1].take,
            ["web/BuyPage.svelte", "web/Other.svelte"]
        );
        assert_eq!(
            cut.fridge.take,
            [
                "crates/store/src/migrations.rs#m2",
                "docs/usage.md",
                ".qual"
            ]
        );
        assert_eq!(rep.fridge, cut.fridge.take);
        assert!(cut.slices.iter().all(|s| s.base.as_deref() == Some("main")));
        // every hunk has exactly one owner (the selector, not resolved here, aside)
        let mut plain = cut.clone();
        plain.slices[0].selects.clear();
        assert!(crate::resolve::resolve(&units, &plain).is_ok(), "{plan}");
        // the derived id finds its intent again: the PR's title comes from it
        let (intents, _) = crate::qual::for_slice(ids[1], &[], &records);
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].id, "int-buy");
    }

    #[test]
    fn a_later_intent_on_the_same_lines_holds_them_and_a_missing_selector_is_named() {
        let units = [unit("a.rs", "h1", 1, 2)];
        let text = [
            rec(
                "old",
                "a.rs",
                "intent",
                "An older purpose",
                "2026-12-01T00:00:00Z",
                &[],
            ),
            rec(
                "new",
                "a.rs",
                "intent",
                "The current purpose",
                "2026-12-05T00:00:00Z",
                &["selector:nope"],
            ),
        ]
        .join("\n");
        let records = crate::qual::parse(&text);
        let (plan, rep) = from_intents(&units, &records, "origin/main", Some("o/r"), &[]);
        let cut = Cut::parse(&plan).unwrap();
        assert_eq!(cut.meta.base.as_deref(), Some("origin/main"));
        assert_eq!(cut.meta.repo.as_deref(), Some("o/r"));
        assert_eq!(cut.slices.len(), 1);
        assert_eq!(cut.slices[0].id, "current-purpose");
        assert_eq!(
            rep.no_hunks,
            [("older-purpose".to_string(), vec!["old".to_string()])]
        );
        assert_eq!(
            rep.undefined_selectors,
            [("current-purpose".to_string(), "nope".to_string())]
        );
        assert!(cut.slices[0].selects.is_empty());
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
