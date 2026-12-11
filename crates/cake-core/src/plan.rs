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
    let mut meta = String::new();
    if name_base {
        meta += &format!("base = {}\n", q(base));
    }
    if let Some(r) = repo {
        meta += &format!("repo = {}\n", q(r));
    }
    let body = draft_on(units, base, nix_out);
    if meta.is_empty() {
        body
    } else {
        format!("[meta]\n{meta}\n{body}")
    }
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
