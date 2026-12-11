//! `cake plan --from-pr-records <dir>`: a cut file from a directory of PR records, the shape
//! toolpath's `pr/` uses today (cut by `pr/cut.sh` with `jj split` by fileset).
//!
//! A record is `NN-<slug>.md`: line 1 `# <title>`, a `Status:` line carrying `Base: <x>`, and a
//! fenced block after a line starting `Paths (` holding a jj fileset, one pattern per line. A record
//! without a Paths block is not cut (it is reported, not sliced). `HOLD.md`'s Paths block is the
//! fridge.
//!
//! jj semantics kept: a bare path (or a quoted `"path"`) is a file or a directory prefix;
//! `glob:"x"` is a glob. `jj split` runs record by record in file order, so a file several records
//! name belongs to the EARLIEST; slices come before HOLD. Cake ranks claims by strength instead
//! (hunk > path > glob, ties contested), so for every file matched by more than one owner the
//! earliest gets the exact path and the exact path is dropped from the rest. Files nothing names
//! are the leftovers: they go in the fridge by exact path and are reported, so the draft is iced
//! and the report says what HOLD.md is missing.

use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::diff::Unit;
use crate::resolve::{claims, glob};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// `pr/NN-<slug>`, the bookmark `pr/cut.sh` gives the piece
    pub id: String,
    pub title: String,
    /// `Base:` from the Status line, verbatim up to the next ` · `
    pub base: Option<String>,
    /// the PR body: the whole record, title line included, as `pr/open.sh` sends it
    /// (`gh pr create --draft --body-file`)
    pub body: String,
    /// the Paths block, one jj fileset pattern per line
    pub paths: Vec<String>,
    /// the `## Proves` section's list items: moved into the plan (`proves`), which owns them
    pub proves: Vec<String>,
    /// the `## Why` and `## What changes` sections, headings kept: seeds the plan's `prose`
    pub prose: String,
}

/// The fenced block after the line starting `Paths (`.
pub fn paths_block(text: &str) -> Vec<String> {
    let mut lines = text.lines().skip_while(|l| !l.starts_with("Paths ("));
    if lines.next().is_none() {
        return vec![];
    }
    let mut fence = 0;
    let mut out = vec![];
    for l in lines {
        if l.trim_start().starts_with("```") {
            fence += 1;
            if fence == 2 {
                break;
            }
            continue;
        }
        if fence == 1 && !l.trim().is_empty() {
            out.push(l.trim().to_string());
        }
    }
    out
}

/// The `heading` line and what follows it, up to the next `## ` heading or a `Paths (` line; "" if absent.
pub fn section(text: &str, heading: &str) -> String {
    let mut lines = text.lines().skip_while(|l| l.trim() != heading);
    let Some(h) = lines.next() else {
        return String::new();
    };
    let rest: Vec<&str> = lines
        .take_while(|l| !l.starts_with("## ") && !l.starts_with("Paths ("))
        .collect();
    format!("{h}\n{}", rest.join("\n")).trim_end().to_string()
}

/// The list items (`- x` or `* x`) under a `## Proves` heading, up to the next heading.
pub fn proves_section(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|l| l.trim() != "## Proves")
        .skip(1)
        .take_while(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let t = l.trim_start();
            t.strip_prefix("- ")
                .or_else(|| t.strip_prefix("* "))
                .map(|x| x.trim().to_string())
        })
        .collect()
}

pub fn parse_record(stem: &str, text: &str) -> Record {
    let title = text
        .lines()
        .next()
        .unwrap_or("")
        .trim_start_matches('#')
        .trim()
        .to_string();
    let body = text.to_string();
    let base = text
        .lines()
        .find(|l| l.starts_with("Status:"))
        .and_then(|l| l.split_once("Base: "))
        .map(|(_, b)| b.split(" · ").next().unwrap_or(b).trim().to_string());
    Record {
        id: format!("pr/{stem}"),
        title,
        base,
        body,
        paths: paths_block(text),
        proves: proves_section(text),
        prose: [section(text, "## Why"), section(text, "## What changes")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

/// One jj fileset pattern as cake `take` selectors, given the paths the diff touches. A bare or
/// quoted path is the file itself and/or `dir/**`; `glob:"x"` is `x`. `None` = a form this does not
/// understand (operators, other kinds), reported and skipped.
pub fn fileset_to_take(pat: &str, paths: &[&str]) -> Option<Vec<String>> {
    let unquote = |s: &str| {
        s.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .map(str::to_string)
    };
    if let Some(g) = pat.strip_prefix("glob:") {
        return Some(vec![unquote(g).unwrap_or_else(|| g.to_string())]);
    }
    let p = match unquote(pat) {
        Some(p) => p,
        None if pat.contains([':', '|', '&', '~', '(', ')', ' ']) => return None,
        None => pat.to_string(),
    };
    let p = p.trim_end_matches('/').to_string();
    let mut out = vec![];
    if paths.iter().any(|x| *x == p) {
        out.push(p.clone());
    }
    let pre = format!("{p}/");
    if paths.iter().any(|x| x.starts_with(&pre)) {
        out.push(format!("{p}/**"));
    }
    if out.is_empty() {
        out.push(p); // names nothing in this diff; kept so the plan reads like the record
    }
    Some(out)
}

fn matches(sel: &str, path: &str) -> bool {
    if sel.contains('*') {
        glob(sel, path)
    } else {
        sel == path
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// records with a Paths block, in cut order
    pub slices: Vec<String>,
    /// records without one (not cut)
    pub not_cut: Vec<String>,
    /// files in the diff no record and not HOLD.md names: put in the fridge by exact path
    pub leftovers: Vec<String>,
    /// files several owners name, with the owner that keeps it (the earliest)
    pub shared: Vec<(String, String, Vec<String>)>,
    /// (owner, pattern) that names nothing in the diff
    pub unmatched: Vec<(String, String)>,
    /// (owner, pattern) in a fileset form this does not translate
    pub untranslated: Vec<(String, String)>,
    /// (slice, Base: text) a base that is neither `main` nor an earlier slice: left to stack on the previous slice
    pub base_unresolved: Vec<(String, String)>,
}

struct Owner {
    id: String,
    take: Vec<String>,
}

/// What a plan drafted from PR records never serves by default: the records and patches themselves
/// (`pr/`), qualifier's local `.qual` annotations, and the CLAUDE.md hunk that points at qualifier.
pub const NEVER: &[&str] = &["pr/**", ".qual", "**/.qual", "CLAUDE.md~qualifier"];

fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// The cut file for `records` over the diff `units`, with `hold` (HOLD.md's Paths) as the fridge.
/// `linear`: every record stacks on the one before, as `pr/cut.sh` cuts them (`jj split` keeps the
/// rest on top), and the `Base:` lines stay in the bodies only; otherwise a `Base:` naming `main`
/// or an earlier record becomes the slice's base. `never`: what no slice may serve (`[fridge]
/// never`); a record's selector that reaches it is narrowed to the rest (exact paths, or hunk ids
/// where a file is partly never served). `repo`: the repository (`owner/name`), written as `[meta]
/// repo`; on an Empathic one an exact path of the Nix class is narrowed out as `never` is, and a
/// glob that reaches it is kept (the fridge takes the Nix it reaches), without the class being
/// listed ([`crate::cut::Cut::never`] adds it).
pub fn plan(
    records: &[Record],
    hold: &[String],
    units: &[Unit],
    base: &str,
    linear: bool,
    never: &[String],
    repo: Option<&str>,
) -> (String, Report) {
    let mut paths: Vec<&str> = units.iter().map(|u| u.path.as_str()).collect();
    paths.dedup();
    let mut rep = Report::default();
    let mut owners: Vec<Owner> = vec![];
    let mut bases: Vec<Option<String>> = vec![];
    let mut cut: Vec<&Record> = vec![];
    for r in records {
        if r.paths.is_empty() {
            rep.not_cut.push(r.id.clone());
            continue;
        }
        let mut take = vec![];
        for p in &r.paths {
            match fileset_to_take(p, &paths) {
                Some(t) => take.extend(t),
                None => rep.untranslated.push((r.id.clone(), p.clone())),
            }
        }
        let b = match r.base.as_deref() {
            _ if linear => None,
            Some("main") => Some("main".to_string()),
            Some(b) if owners.iter().any(|o| o.id == b) => Some(b.to_string()),
            Some(b) => {
                rep.base_unresolved.push((r.id.clone(), b.to_string()));
                None
            }
            None => None,
        };
        rep.slices.push(r.id.clone());
        owners.push(Owner {
            id: r.id.clone(),
            take,
        });
        bases.push(b);
        cut.push(r);
    }
    let mut ftake = vec![];
    for p in hold {
        match fileset_to_take(p, &paths) {
            Some(t) => ftake.extend(t),
            None => rep.untranslated.push(("fridge".into(), p.clone())),
        }
    }
    owners.push(Owner {
        id: "fridge".into(),
        take: ftake,
    });

    for o in &owners {
        for t in &o.take {
            if !paths.iter().any(|p| matches(t, p)) {
                rep.unmatched.push((o.id.clone(), t.clone()));
            }
        }
    }
    // earliest owner keeps a shared file (jj split order); nothing named = a leftover
    for p in &paths {
        let who: Vec<usize> = (0..owners.len())
            .filter(|&i| owners[i].take.iter().any(|t| matches(t, p)))
            .collect();
        match who.as_slice() {
            [] => rep.leftovers.push(p.to_string()),
            [_] => {}
            [w, rest @ ..] => {
                for &i in rest {
                    owners[i].take.retain(|t| t != p);
                }
                if !owners[*w].take.iter().any(|t| t == p) {
                    owners[*w].take.push(p.to_string());
                }
                rep.shared.push((
                    p.to_string(),
                    owners[*w].id.clone(),
                    rest.iter().map(|&i| owners[i].id.clone()).collect(),
                ));
            }
        }
    }
    let n = owners.len() - 1;
    owners[n].take.extend(rep.leftovers.iter().cloned());
    let nix: &[&str] = if repo.is_some_and(crate::cut::is_empathic) {
        crate::cut::EMPATHIC_NIX
    } else {
        &[]
    };
    let own_never = |u: &Unit| never.iter().any(|x| claims(x, u));
    let nix_never = |u: &Unit| nix.iter().any(|x| claims(x, u));
    for o in owners[..n].iter_mut() {
        let mut take: Vec<String> = vec![];
        for t in &o.take {
            // a glob (`src/**`) that reaches the Nix class is kept: the fridge takes what it
            // reaches there quietly (`resolve`), so a file added under it later is still claimed
            let by_glob = t.contains('*');
            let is_never = |u: &Unit| own_never(u) || (!by_glob && nix_never(u));
            let hits: Vec<&Unit> = units.iter().filter(|u| claims(t, u)).collect();
            if !hits.iter().any(|u| is_never(u)) {
                take.push(t.clone());
                continue;
            }
            for u in hits.iter().filter(|u| !is_never(u)) {
                let partly = units.iter().any(|x| x.path == u.path && is_never(x));
                let sel = if partly {
                    format!("{}#{}", u.path, u.id)
                } else {
                    u.path.clone()
                };
                if !take.contains(&sel) {
                    take.push(sel);
                }
            }
        }
        o.take = take;
    }

    let list = |t: &[String]| {
        t.iter()
            .map(|s| format!("  {},\n", q(s)))
            .collect::<String>()
    };
    let mut out = format!(
        "# drafted by `cake plan --from-pr-records`: one slice per record with a Paths block, in file order;\n\
         # HOLD.md is the fridge; a file several records name stays with the earliest (jj split order)\n\
         # the ids are the branch names pr/cut.sh makes; PRs on the base go into main\n\
         [meta]\nbase = {}\ntrunk = \"main\"\nhead_prefix = \"\"\n",
        q(base)
    );
    if let Some(r) = repo {
        out += &format!("repo = {}\n", q(r));
    }
    if linear {
        out += "# linear: each slice stacks on the one before (pr/cut.sh order); the Base: lines are in the bodies\n";
    }
    for (i, r) in cut.iter().enumerate() {
        out += &format!("\n[[slice]]\nid = {}\ntitle = {}\n", q(&r.id), q(&r.title));
        if let Some(b) = &bases[i] {
            out += &format!("base = {}\n", q(b));
        }
        // the body is derived by `cake serve pr`, never copied from the record; draft as
        // pr/open.sh opens it
        out += "draft = true\n";
        if !r.prose.is_empty() {
            out += &format!("prose = {}\n", q(&r.prose));
        }
        if !r.proves.is_empty() {
            out += &format!(
                "proves = [\n{}]\n",
                r.proves
                    .iter()
                    .map(|p| format!("  {},\n", q(p)))
                    .collect::<String>()
            );
        }
        out += &format!("take = [\n{}]\n", list(&owners[i].take));
    }
    out += "\n[fridge]\nwhy = \"HOLD.md: not in any PR\"\n";
    if !never.is_empty() {
        out += &format!("never = [\n{}]\n", list(never));
    }
    if !rep.leftovers.is_empty() {
        out += &format!(
            "# {} leftover file(s) after the HOLD.md patterns: no record and not HOLD.md names them\n",
            rep.leftovers.len()
        );
    }
    out += &format!("take = [\n{}]\n", list(&owners[n].take));
    (out, rep)
}

/// `NN-<slug>.md` -> NN (any number of digits, then `-`).
fn number(name: &str) -> Option<u64> {
    let (n, _) = name.split_once('-')?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok())?
}

/// Read `dir`'s `NN-<slug>.md` records (in numeric order) and `HOLD.md`'s Paths.
pub fn read_dir(dir: &Path) -> Result<(Vec<Record>, Vec<String>)> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".md") && number(n).is_some())
        .collect();
    // numeric order: `pr/100-*` comes after `pr/99-*` (a `[0-9][0-9]-*.md` glob never sees it)
    names.sort_by_key(|n| (number(n), n.clone()));
    let mut recs = vec![];
    for n in names {
        let text = std::fs::read_to_string(dir.join(&n))?;
        recs.push(parse_record(n.trim_end_matches(".md"), &text));
    }
    let hold = match std::fs::read_to_string(dir.join("HOLD.md")) {
        Ok(t) => paths_block(&t),
        Err(_) => vec![],
    };
    Ok((recs, hold))
}
