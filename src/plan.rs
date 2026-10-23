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
/// the root files together in `pr/root`, an empty fridge. Iced as written.
pub fn draft(units: &[Unit]) -> String {
    let mut dirs: Vec<String> = Vec::new();
    let mut root: Vec<String> = Vec::new();
    for u in units {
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
            "\n[[slice]]\nid = {}\ntitle = {}\ntake = [{}]\n",
            q(&id),
            q(d),
            q(&format!("{d}/**"))
        );
    }
    if !root.is_empty() {
        let take: Vec<String> = root.iter().map(|p| q(p)).collect();
        out += &format!(
            "\n[[slice]]\nid = \"pr/root\"\ntitle = \"root files\"\ntake = [{}]\n",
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
                        .map(|&i| HunkRef {
                            path: units[i].path.clone(),
                            id: units[i].id.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            owner: o,
        })
        .collect()
}

/// Send the hunk `path#id` to `owner` (a slice id or `fridge`): drop the selector from wherever it
/// was named and add it to the target. A hunk selector outranks any path or glob, so it wins.
/// Comments in the file are not kept.
pub fn move_hunk(plan: &str, selector: &str, owner: &str) -> Result<String> {
    if !selector.contains('#') {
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
