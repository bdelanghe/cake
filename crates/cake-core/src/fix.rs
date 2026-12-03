//! `cake fix`: place hunks so every slice passes its own [`crate::check`], instead of a person
//! running `cake move` after CI fails.
//!
//! Runs each slice's check in stack order (cached by its tree). The first failing slice gets a
//! candidate move, cheapest first:
//! - `[meta] check_reads`: a path the check reads from the slice's own pushed tree but that some
//!   other owner holds — move it back into the failing slice.
//! - `[meta] check_provides`: a tool the check needs that only a later slice's hunk installs, and
//!   the failing slice's own hunk names that tool — move the hunk forward to the owner that
//!   provides it.
//! - a literal path or directory the failing slice's own added lines name, owned (whole or in
//!   part) by a slice outside its chain — move the referencing hunk to whichever such owner holds
//!   the most of it.
//! - bisection: each of the failing slice's own hunks, tried one at a time, moved to the next
//!   slice in the plan (a bounded number of tries).
//!
//! Every candidate is verified before it is proposed: applied to a scratch copy of the plan,
//! re-iced (which also re-runs [`crate::deps::deps`], so a move that breaks a use-before-definition
//! is rejected the same way `cake ice` would refuse it), re-baked, and re-checked — the failing
//! slice must now pass, and no slice that passed before must now fail. A plan whose slices are
//! whole commits ([`crate::cut::Cut::by_commit`]) has no hunks to move; `fix` only runs its checks.
//!
//! Never proposes a move into or out of the fridge: [`crate::cut::Hold::never`] is the plan
//! author's word, not something a failing check gets to override.
//!
//! A candidate is always a whole hunk (`path#id`), and a `cake move` only changes `take`. A plan
//! owns changed lines, so a hunk can be split between owners (each holding some of its lines),
//! and a slice can hold lines through `selects`. A candidate whose hunk is split, or whose lines
//! its owner holds through `selects`, is skipped, never tried: it is reported in
//! [`Report::tried`] as `skipped: <why>`, naming who holds which lines, for a person to move the
//! lines (`cake move path:+N-M <slice>`) or edit the selector. `fix` never proposes a line move.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;

use crate::bake::{Baked, bake_report};
use crate::check;
use crate::cut::Cut;
use crate::diff::{Unit, lines};
use crate::lock;
use crate::plan::move_hunk;
use crate::tree::{self, Owned};

/// A proposed `cake move <selector> <to>`, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub selector: String,
    pub to: String,
    pub why: String,
}

/// One slice's check, as `fix` saw it on the way to the result reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceCheck {
    pub slice: String,
    /// `None`: the slice has no check ([`Cut::check_of`]).
    pub ok: Option<bool>,
    pub cached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    /// The plan text after every verified move (unchanged when none were needed or found).
    pub plan: String,
    pub moves: Vec<Move>,
    /// Every slice's check on the LAST round run (after the moves in `moves`).
    pub checks: Vec<SliceCheck>,
    /// `true`: every slice with a check now passes.
    pub fixed: bool,
    /// The slice `fix` is stuck on, when `fixed` is false and no further move verified.
    pub stuck: Option<String>,
    /// The stuck slice's check output (its last lines).
    pub log: String,
    /// Every candidate move tried on the round `fix` got stuck on (single moves, then each
    /// same-destination group, then the union of all of them), with why it did not verify: "not
    /// iced", "does not build", "no progress: first failure <slice>", or "no progress: destination
    /// <slice> fails its own check after the move". A candidate `fix` skipped without trying it (a
    /// hunk split between owners, or lines its owner holds through `selects`) comes first, as
    /// "skipped: <why>". Empty when `fixed`.
    pub tried: Vec<(Move, String)>,
    /// true when the round this report comes from ran no check at all: the plan declares no
    /// `[meta] check` and no slice overrides one, or `--only` matched no slice that has one.
    /// `fixed` is never true alongside this — there is nothing it could mean for every check to
    /// pass when none ran.
    pub ran_no_checks: bool,
}

/// `fix` never pushes or points a branch; its baked commits only need a name to exist.
fn branch_of(id: &str) -> String {
    format!("cake-fix/{id}")
}

/// Every owner that holds changed lines of each unit, in `units` order: one, unless the unit is
/// split between owners. A unit nobody holds counts as the fridge's.
fn owners_vec(units: &[Unit], owned: &Owned) -> Vec<Vec<String>> {
    let mut owners = vec![vec![]; units.len()];
    for (o, ix) in owned.iter() {
        for &i in ix {
            owners[i].push(o.clone());
        }
    }
    for os in &mut owners {
        if os.is_empty() {
            os.push("fridge".to_string());
        }
    }
    owners
}

/// The unit a hunk selector `path#id` names.
fn unit_of(units: &[Unit], selector: &str) -> Option<usize> {
    let (path, id) = selector.split_once('#')?;
    units.iter().position(|u| u.path == path && u.id == id)
}

/// A `[meta] check_provides` value (a hunk selector `path#id`, or a slice id / `fridge`) to the
/// owners it names: every owner of the hunk's changed lines, or the slice / `fridge` itself.
/// `None` when a selector matches nothing in the diff.
fn provided_by(
    cut: &Cut,
    units: &[Unit],
    owners: &[Vec<String>],
    sel: &str,
) -> Option<Vec<String>> {
    if sel.contains('#') {
        unit_of(units, sel).map(|i| owners[i].clone())
    } else if sel == "fridge" || cut.slices.iter().any(|s| s.id == sel) {
        Some(vec![sel.to_string()])
    } else {
        None
    }
}

/// Every slice's hidden-tool list ([`check::run`]'s `hidden`): the `[meta] check_provides` tools
/// whose declared owner is not in that slice's chain (for a split hunk, any of its owners: the
/// tool is there only once all of its lines are). Empty units/owners (a by-commit plan, or no
/// `check_provides`) gives every slice an empty list.
fn hidden_map(cut: &Cut, units: &[Unit], owners: &[Vec<String>]) -> BTreeMap<String, Vec<String>> {
    cut.slices
        .iter()
        .map(|s| {
            let hidden = cut
                .meta
                .check_provides
                .iter()
                .filter_map(|(tool, sel)| {
                    let by = provided_by(cut, units, owners, sel)?;
                    (!by.iter().all(|o| cut.sees(&s.id, o))).then(|| tool.clone())
                })
                .collect();
            (s.id.clone(), hidden)
        })
        .collect()
}

/// Why `fix` cannot try `m` (a move of a whole hunk, `path#id`, by changing `take`), or `None`
/// when it can: the hunk is split between owners, and a move of all of it would take or contest
/// the lines each other owner holds; or its owner holds lines of it through `selects`, which a
/// `cake move` never edits (the moved `path#id` would contest the selector's lines).
fn unmovable(
    cut: &Cut,
    units: &[Unit],
    owned: &Owned,
    owners: &[Vec<String>],
    m: &Move,
) -> Option<String> {
    let i = unit_of(units, &m.selector)?;
    let u = &units[i];
    if owners[i].len() > 1 {
        let held: Vec<String> = owners[i]
            .iter()
            .map(|o| format!("{o} holds {}", owned.held(u, i, o)))
            .collect();
        return Some(format!(
            "{} is split between owners ({}); fix moves only a hunk one owner holds whole",
            m.selector,
            held.join(", ")
        ));
    }
    let from = &owners[i][0];
    let s = cut.slices.iter().find(|s| &s.id == from)?;
    let ls = lines(u);
    let names: Vec<String> = s
        .selects
        .iter()
        .filter(|n| {
            cut.selections
                .get(n.as_str())
                .is_some_and(|sel| ls.iter().any(|l| sel.holds(&u.path, l)))
        })
        .map(|n| format!("{n:?}"))
        .collect();
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "{from} holds {} through selects = [{}]; a cake move changes take, never a selector file",
        m.selector,
        names.join(", ")
    ))
}

fn added_lines(u: &Unit) -> impl Iterator<Item = &str> {
    u.body
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
}

/// Quoted string literals on a line (`"like/this"`), long enough and plain enough to be a path or
/// a tool name worth matching; comments and code both count (a false lead names a move a human
/// can decline; a missed one is a check nobody can fix automatically).
fn literals(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut in_str = false;
    for c in line.chars() {
        if c == '"' {
            if in_str && cur.len() > 2 && !cur.contains(' ') && !cur.contains('\\') {
                out.push(cur.clone());
            }
            cur.clear();
            in_str = !in_str;
        } else if in_str {
            cur.push(c);
        }
    }
    out
}

/// `[meta] check_reads` paths the failing slice's chain lacks: propose moving them back into it.
fn config_read_candidates(
    cut: &Cut,
    units: &[Unit],
    owners: &[Vec<String>],
    failing: &str,
) -> Vec<Move> {
    let mut out = vec![];
    for path in &cut.meta.check_reads {
        let mut missing: Vec<usize> = vec![];
        let mut any = false;
        for (i, u) in units.iter().enumerate() {
            if u.path != *path {
                continue;
            }
            any = true;
            if owners[i].iter().any(|o| o != "fridge" && !cut.sees(failing, o)) {
                missing.push(i);
            }
        }
        if !any || missing.is_empty() {
            continue;
        }
        for i in missing {
            out.push(Move {
                selector: format!("{}#{}", units[i].path, units[i].id),
                to: failing.to_string(),
                why: format!(
                    "{path} is read from {failing}'s own pushed tree ([meta] check_reads); move it back into {failing}"
                ),
            });
        }
    }
    out
}

/// `[meta] check_provides` tools the failing slice's own hunks name, whose declared owner its
/// chain lacks: propose moving the naming hunk forward to that owner.
fn tool_provide_candidates(
    cut: &Cut,
    units: &[Unit],
    owners: &[Vec<String>],
    failing: &str,
    hidden: &[String],
) -> Vec<Move> {
    // (is a tests/ path, how many added lines name the tool, the move): a crate's `src/` can
    // mention a tool's name in passing (a doc comment, a constant); the test that actually runs
    // it is the real lead, so it must sort first, not get capped out by unrelated `src/` files.
    let mut ranked: Vec<(bool, usize, Move)> = vec![];
    for tool in hidden {
        let Some(sel) = cut.meta.check_provides.get(tool) else {
            continue;
        };
        let Some(by) = provided_by(cut, units, owners, sel) else {
            continue;
        };
        // a providing hunk split between owners has no one owner to move the naming hunk to
        let [owner] = by.as_slice() else {
            continue;
        };
        if owner == "fridge" || owner == failing {
            continue;
        }
        for (i, u) in units.iter().enumerate() {
            if !owners[i].iter().any(|o| o == failing) || !u.path.ends_with(".rs") {
                continue;
            }
            let count = added_lines(u).filter(|l| l.contains(tool.as_str())).count();
            if count == 0 {
                continue;
            }
            ranked.push((
                u.path.contains("tests/"),
                count,
                Move {
                    selector: format!("{}#{}", u.path, u.id),
                    to: owner.clone(),
                    why: format!(
                        "{}#{} needs `{tool}`, which only {owner}'s own hunk provides ([meta] check_provides)",
                        u.path, u.id
                    ),
                },
            ));
        }
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    ranked.into_iter().map(|(_, _, m)| m).collect()
}

/// `lit` resolved against the file that names it: as a repo-root path, and (Rust's own idiom,
/// `concat!(env!("CARGO_MANIFEST_DIR"), ...)` or `crate_dir().join(...)`) against the crate root
/// ([`crate::deps::crate_of`] of `referencing_path`). `..` segments are popped, not walked.
fn resolved_against(referencing_path: &str, lit: &str) -> Vec<String> {
    let norm = |base: &str| -> String {
        let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
        for seg in lit.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        parts.join("/")
    };
    let crate_root = crate::deps::crate_of(referencing_path);
    let mut out = vec![norm("")];
    if !crate_root.is_empty() && crate_root != referencing_path {
        out.push(norm(crate_root.trim_end_matches('/')));
    }
    out.sort();
    out.dedup();
    out
}

/// A literal path or directory prefix a `.rs` file among the failing slice's own added lines
/// names, owned (whole or in part) outside its chain: propose moving the naming hunk to
/// whichever such owner holds the most of what is named. Only `.rs` files are scanned: a goldens
/// or fixtures slice can hold thousands of quoted strings in data files, and each false lead
/// costs a full re-ice, re-bake and re-check.
fn path_literal_candidates(
    cut: &Cut,
    units: &[Unit],
    owners: &[Vec<String>],
    failing: &str,
) -> Vec<Move> {
    let all_paths: BTreeSet<&str> = units.iter().map(|u| u.path.as_str()).collect();
    let mut out = vec![];
    for (i, u) in units.iter().enumerate() {
        if !owners[i].iter().any(|o| o == failing) || !u.path.ends_with(".rs") {
            continue;
        }
        let mut lits: Vec<String> = vec![];
        for l in added_lines(u) {
            lits.extend(literals(l));
        }
        lits.sort();
        lits.dedup();
        for lit in &lits {
            for candidate in resolved_against(&u.path, lit) {
                let matches: Vec<&str> = all_paths
                    .iter()
                    .copied()
                    .filter(|p| *p == candidate || p.starts_with(&format!("{candidate}/")))
                    .collect();
                if matches.is_empty() {
                    continue;
                }
                let mut tally: BTreeMap<&str, usize> = BTreeMap::new();
                for p in &matches {
                    for (j, u2) in units.iter().enumerate() {
                        if u2.path != *p {
                            continue;
                        }
                        for o in &owners[j] {
                            if o == "fridge" || cut.sees(failing, o) {
                                continue;
                            }
                            *tally.entry(o.as_str()).or_default() += 1;
                        }
                    }
                }
                let Some((best, _)) = tally.into_iter().max_by_key(|(_, c)| *c) else {
                    continue;
                };
                out.push(Move {
                    selector: format!("{}#{}", u.path, u.id),
                    to: best.to_string(),
                    why: format!(
                        "{}#{} names `{lit}` ({candidate}), which {best} owns",
                        u.path, u.id
                    ),
                });
            }
        }
    }
    out
}

/// The bounded fallback: each of the failing slice's own hunks, moved to the next slice in the
/// plan, capped at `cap` candidates (no heuristic found a target, so every one is tried).
fn bisect_candidates(
    cut: &Cut,
    units: &[Unit],
    owners: &[Vec<String>],
    failing: &str,
    cap: usize,
) -> Vec<Move> {
    let Some(fi) = cut.slices.iter().position(|s| s.id == failing) else {
        return vec![];
    };
    let Some(next) = cut.slices.get(fi + 1) else {
        return vec![];
    };
    units
        .iter()
        .enumerate()
        .filter(|(i, _)| owners[*i].iter().any(|o| o == failing))
        .take(cap)
        .map(|(_, u)| Move {
            selector: format!("{}#{}", u.path, u.id),
            to: next.id.clone(),
            why: format!(
                "bisection: {failing} has no declared or textual lead; tried moving {}#{} forward to {}",
                u.path, u.id, next.id
            ),
        })
        .collect()
}

/// The first failing slice's id and its check's log; `None` when nothing failed.
type Failure = Option<(String, String)>;

/// Every slice with a check, run in plan order against `baked` (cached by tree, parent tree, the
/// command and `hidden[slice]`). `only`: non-empty restricts which slices' checks run at all (the
/// rest are reported as `ok: None`, exactly like a slice with no check) — for a plan with many
/// slices, so a targeted run only pays for the ones in question. Stops at (and returns) the first
/// failure; `None` when every slice checked passed.
#[allow(clippy::too_many_arguments)]
fn run_all(
    repo: &Path,
    cut: &Cut,
    baked: &[Baked],
    hidden: &BTreeMap<String, Vec<String>>,
    cache_dir: Option<&Path>,
    only: &[String],
    timeout: Duration,
) -> Result<(Vec<SliceCheck>, Failure)> {
    let mut checks = vec![];
    let mut failing = None;
    for s in &cut.slices {
        let Some(b) = baked.iter().find(|b| b.slice == s.id) else {
            continue;
        };
        if !only.is_empty() && !only.contains(&s.id) {
            checks.push(SliceCheck {
                slice: s.id.clone(),
                ok: None,
                cached: false,
            });
            continue;
        }
        let Some(cmd) = cut.check_of(&s.id) else {
            checks.push(SliceCheck {
                slice: s.id.clone(),
                ok: None,
                cached: false,
            });
            continue;
        };
        let empty = vec![];
        let hidden = hidden.get(&s.id).unwrap_or(&empty);
        let outcome = check::run(repo, b, cmd, hidden, cache_dir, timeout)?;
        checks.push(SliceCheck {
            slice: s.id.clone(),
            ok: Some(outcome.ok),
            cached: outcome.cached,
        });
        if !outcome.ok {
            failing = Some((s.id.clone(), outcome.log));
            break;
        }
    }
    Ok((checks, failing))
}

/// The diff's units, who owns each changed line, and `cut` with its named selectors' selections
/// attached ([`crate::selector::attached`]; [`unmovable`] reads them).
fn resolve_units(repo: &Path, base: &str, wip: &str, cut: &Cut) -> Result<(Vec<Unit>, Owned, Cut)> {
    if cut.by_commit() {
        return Ok((vec![], Owned::default(), cut.clone()));
    }
    let cut = crate::selector::attached(cut, repo, base, wip, None, None)?.into_owned();
    let (units, owned) = tree::resolved(repo, base, wip, &cut)?;
    Ok((units, owned, cut))
}

/// Place hunks so every slice's check passes, trying up to `max_rounds` moves. Pure: `fix` reads
/// the repo and runs checks in scratch directories, and never writes the plan, the lock or any
/// ref; the caller decides whether to write `Report::plan` back (`cake fix --apply`).
#[allow(clippy::too_many_arguments)]
pub fn fix(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    gate: Option<&str>,
    cache_dir: Option<&Path>,
    max_rounds: usize,
    only: &[String],
    timeout: Duration,
) -> Result<Report> {
    let mut plan_text = plan_text.to_string();
    let mut cut = Cut::parse(&plan_text)?;
    // fail closed, up front, rather than silently running nothing: a typo'd `--only` id would
    // otherwise check zero slices and (before this existed) still report "fixed".
    for id in only {
        if !cut.slices.iter().any(|s| &s.id == id) {
            anyhow::bail!("--only names a slice that is not in the plan: {id}");
        }
    }
    let mut moves: Vec<Move> = vec![];
    let mut last_checks = vec![];
    let mut last_fail: Option<(String, String)> = None;

    for _round in 0..max_rounds.max(1) {
        let lock = lock::ice(repo, base, wip, &plan_text, &cut)
            .map_err(|why| anyhow::anyhow!(why.join("; ")))
            .map_err(|e| anyhow::anyhow!("not iced after {} move(s): {e}", moves.len()))?;
        let (baked, broken) = bake_report(repo, base, wip, &cut, &lock, branch_of, gate, None)?;
        if !broken.is_empty() {
            anyhow::bail!(
                "{} slice(s) do not build after {} move(s); fix cannot check what will not bake:\n{}",
                broken.len(),
                moves.len(),
                broken.join("\n")
            );
        }

        let (units, owned, attached) = resolve_units(repo, base, wip, &cut)?;
        let owners = owners_vec(&units, &owned);
        let hidden = hidden_map(&cut, &units, &owners);

        let (checks, failing) = run_all(repo, &cut, &baked, &hidden, cache_dir, only, timeout)?;
        let any_checked = checks.iter().any(|c| c.ok.is_some());
        last_checks = checks;
        last_fail = failing.clone();
        let Some((failing_id, log)) = failing else {
            return Ok(Report {
                plan: plan_text,
                moves,
                checks: last_checks,
                // nothing failed, but "fixed" claims every check passed — a claim that needs at
                // least one check to have actually run; see `ran_no_checks`'s doc.
                fixed: any_checked,
                stuck: None,
                log: if any_checked {
                    String::new()
                } else {
                    "nothing to check: the plan has no [meta] check or slice check, or --only matched none that do".to_string()
                },
                tried: vec![],
                ran_no_checks: !any_checked,
            });
        };
        if cut.by_commit() {
            return Ok(Report {
                plan: plan_text,
                moves,
                checks: last_checks,
                fixed: false,
                stuck: Some(failing_id),
                log,
                tried: vec![],
                ran_no_checks: false,
            });
        }

        let empty = vec![];
        let failing_hidden = hidden.get(&failing_id).unwrap_or(&empty);
        let mut candidates = config_read_candidates(&cut, &units, &owners, &failing_id);
        candidates.extend(tool_provide_candidates(
            &cut,
            &units,
            &owners,
            &failing_id,
            failing_hidden,
        ));
        candidates.extend(path_literal_candidates(
            &cut,
            &units,
            &owners,
            &failing_id,
        ));
        if candidates.is_empty() {
            candidates = bisect_candidates(&cut, &units, &owners, &failing_id, 5);
        }
        // never a move into the fridge, or of a hunk the fridge holds any line of: `[fridge]` is
        // the plan author's word, not something a failing check gets to override.
        candidates.retain(|m| {
            m.to != "fridge"
                && !unit_of(&units, &m.selector)
                    .is_some_and(|i| owners[i].iter().any(|o| o == "fridge"))
        });
        // dedup by selector alone (one hunk cannot go to two places in the same batch), keep the
        // heuristics' priority order.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        candidates.retain(|m| seen.insert(m.selector.clone()));
        // a whole-hunk move that cannot place what it means to (a split hunk, lines held through
        // `selects`) is skipped with why, before the cap: it costs no round trip.
        let mut tried: Vec<(Move, String)> = vec![];
        candidates.retain(|m| match unmovable(&attached, &units, &owned, &owners, m) {
            Some(why) => {
                tried.push((m.clone(), format!("skipped: {why}")));
                false
            }
            None => true,
        });
        // cap how many expensive re-ice/re-bake/re-check round trips one failing slice can cost.
        const MAX_CANDIDATES_PER_FAILURE: usize = 6;
        candidates.truncate(MAX_CANDIDATES_PER_FAILURE);

        let mut accepted: Option<(String, Vec<Move>)> = None;

        // 1. each candidate alone — the common case, and the cheapest.
        for cand in &candidates {
            match verify_batch(
                repo,
                base,
                wip,
                &plan_text,
                gate,
                cache_dir,
                &cut,
                &failing_id,
                only,
                timeout,
                std::slice::from_ref(cand),
            ) {
                Ok((Some(new_plan), _)) => {
                    accepted = Some((new_plan, vec![cand.clone()]));
                    break;
                }
                Ok((None, reason)) => tried.push((cand.clone(), reason)),
                Err(e) => tried.push((cand.clone(), format!("error: {e:#}"))),
            }
        }

        // 2. a failing slice can have more than one fault at once (several tests in one `cargo
        // test`, say): try each group of candidates that share a destination as one batch —
        // still a single, coherent move of "this slice's trouble" to "that owner".
        if accepted.is_none() && candidates.len() > 1 {
            let mut by_to: BTreeMap<&str, Vec<Move>> = BTreeMap::new();
            for c in &candidates {
                by_to.entry(c.to.as_str()).or_default().push(c.clone());
            }
            for group in by_to.values() {
                if group.len() < 2 {
                    continue; // already tried alone, above
                }
                match verify_batch(
                    repo,
                    base,
                    wip,
                    &plan_text,
                    gate,
                    cache_dir,
                    &cut,
                    &failing_id,
                    only,
                    timeout,
                    group,
                ) {
                    Ok((Some(new_plan), _)) => {
                        accepted = Some(minimize_batch(
                            repo,
                            base,
                            wip,
                            &plan_text,
                            gate,
                            cache_dir,
                            &cut,
                            &failing_id,
                            only,
                            timeout,
                            group,
                            new_plan,
                        )?);
                        break;
                    }
                    Ok((None, reason)) => {
                        tried.extend(group.iter().cloned().map(|m| (m, reason.clone())));
                    }
                    Err(e) => {
                        let reason = format!("error: {e:#}");
                        tried.extend(group.iter().cloned().map(|m| (m, reason.clone())));
                    }
                }
            }
        }

        // 3. the union of every candidate, in case the slice's faults need moves to different
        // owners at once.
        if accepted.is_none() && candidates.len() > 1 {
            match verify_batch(
                repo,
                base,
                wip,
                &plan_text,
                gate,
                cache_dir,
                &cut,
                &failing_id,
                only,
                timeout,
                &candidates,
            ) {
                Ok((Some(new_plan), _)) => {
                    accepted = Some(minimize_batch(
                        repo,
                        base,
                        wip,
                        &plan_text,
                        gate,
                        cache_dir,
                        &cut,
                        &failing_id,
                        only,
                        timeout,
                        &candidates,
                        new_plan,
                    )?);
                }
                Ok((None, reason)) => {
                    tried.extend(candidates.iter().cloned().map(|m| (m, reason.clone())));
                }
                Err(e) => {
                    let reason = format!("error: {e:#}");
                    tried.extend(candidates.iter().cloned().map(|m| (m, reason.clone())));
                }
            }
        }

        let Some((new_plan, mut accepted_moves)) = accepted else {
            return Ok(Report {
                plan: plan_text,
                moves,
                checks: last_checks,
                fixed: false,
                stuck: Some(failing_id),
                log,
                tried,
                ran_no_checks: false,
            });
        };
        plan_text = new_plan;
        cut = Cut::parse(&plan_text)?;
        moves.append(&mut accepted_moves);
    }

    Ok(Report {
        plan: plan_text,
        moves,
        checks: last_checks,
        fixed: false,
        stuck: last_fail.as_ref().map(|(s, _)| s.clone()),
        log: last_fail.map(|(_, l)| l).unwrap_or_default(),
        tried: vec![],
        ran_no_checks: false,
    })
}

/// `batch` already verifies (`verified_plan` is its result); try dropping each member in turn
/// (never below one) and keep the drop when the smaller batch still verifies, so a batch that
/// carries a correct move alongside a false lead (an H1 literal that also happens to match some
/// unrelated owner) does not report the false lead as part of the fix. At most `batch.len()`
/// extra verifies, and only on this path — single candidates never reach here.
#[allow(clippy::too_many_arguments)]
fn minimize_batch(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    gate: Option<&str>,
    cache_dir: Option<&Path>,
    cut: &Cut,
    failing_id: &str,
    only: &[String],
    timeout: Duration,
    batch: &[Move],
    verified_plan: String,
) -> Result<(String, Vec<Move>)> {
    let mut current = batch.to_vec();
    let mut current_plan = verified_plan;
    let mut i = 0;
    while current.len() > 1 && i < current.len() {
        let mut without = current.clone();
        without.remove(i);
        match verify_batch(
            repo, base, wip, plan_text, gate, cache_dir, cut, failing_id, only, timeout, &without,
        )? {
            (Some(new_plan), _) => {
                current = without;
                current_plan = new_plan;
                // do not advance `i`: re-check the same position against the now-shorter list
            }
            (None, _) => i += 1,
        }
    }
    Ok((current_plan, current))
}

/// Apply every move in `batch`, in order, to a scratch copy of the plan, re-ice (which also
/// re-runs `cake deps`), re-bake and re-check every slice: `(Some(new_plan_text), _)` when this
/// is PROGRESS — `failing_id` now passes and the new run's first failure, if any, sits strictly
/// later in `cut`'s plan order (so nothing that passed before has regressed, and the next round
/// picks up the next, independent, failure). `(None, reason)` when it does not verify: "not
/// iced", "does not build", "no progress: first failure <slice>", or "no progress: destination
/// <slice> fails its own check after the move" (that destination's own check failed, for a reason
/// `fix` does not try to diagnose — it may be the same fault, or something else entirely).
#[allow(clippy::too_many_arguments)]
fn verify_batch(
    repo: &Path,
    base: &str,
    wip: &str,
    plan_text: &str,
    gate: Option<&str>,
    cache_dir: Option<&Path>,
    cut: &Cut,
    failing_id: &str,
    only: &[String],
    timeout: Duration,
    batch: &[Move],
) -> Result<(Option<String>, String)> {
    let mut new_plan = plan_text.to_string();
    for m in batch {
        new_plan = move_hunk(&new_plan, &m.selector, &m.to)?;
    }
    let new_cut = Cut::parse(&new_plan)?;
    let lock = match lock::ice(repo, base, wip, &new_plan, &new_cut) {
        Ok(l) => l,
        Err(_) => return Ok((None, "not iced".to_string())),
    };
    let (baked, broken) = bake_report(repo, base, wip, &new_cut, &lock, branch_of, gate, None)?;
    if !broken.is_empty() {
        return Ok((None, "does not build".to_string()));
    }
    let (units, owned, _) = resolve_units(repo, base, wip, &new_cut)?;
    let owners = owners_vec(&units, &owned);
    let hidden = hidden_map(&new_cut, &units, &owners);
    let (_checks, failing) = run_all(repo, &new_cut, &baked, &hidden, cache_dir, only, timeout)?;
    let failing_pos = cut.slices.iter().position(|s| s.id == failing_id);
    let progress = match &failing {
        None => true,
        Some((new_failing_id, _)) => {
            let new_pos = cut.slices.iter().position(|s| &s.id == new_failing_id);
            // the move changed the slice list in a way position lookup cannot see (should not
            // happen: `move_hunk` never adds or removes slices) counts as no progress too.
            matches!((failing_pos, new_pos), (Some(fp), Some(np)) if np > fp)
        }
    };
    if !progress {
        let why = match &failing {
            Some((id, _)) => format!("no progress: first failure {id}"),
            None => unreachable!("progress is true when there is no failure"),
        };
        return Ok((None, why));
    }
    // a slice standing on the one a hunk left does not change tree, so a fault that fails every
    // slice alike (a genuinely broken test, not a placement problem) can look like "progress"
    // forever, one slice at a time: moving the hunk never fixes it, it just arrives WITH it. Each
    // destination's own check (cached, so this is free when `run_all` already reached it) must
    // pass on its own, not merely sit later than where the search started. This runs regardless
    // of `--only`: `--only` narrows which slice `fix` is searching a fix FOR, never which
    // destination's check a verified move is allowed to skip — a move this blind to its own
    // destination could be reported as "fixed" while silently landing broken code there.
    let destinations: BTreeSet<&str> = batch.iter().map(|m| m.to.as_str()).collect();
    for to in destinations {
        let Some(b) = baked.iter().find(|b| b.slice == to) else {
            continue;
        };
        let Some(cmd) = new_cut.check_of(to) else {
            continue;
        };
        let empty = vec![];
        let h = hidden.get(to).unwrap_or(&empty);
        let outcome = check::run(repo, b, cmd, h, cache_dir, timeout)?;
        if !outcome.ok {
            // this says only what cake knows: `to`'s own check fails now. It may be the SAME
            // fault arriving with the hunk, or something else entirely (on the real toolpath
            // plan, pr/118's own `qualifier.rs` fails on a missing `.qual` anchor — a documented,
            // unrelated gap, not a placement problem) — `fix` cannot tell those apart, so it never
            // claims to.
            return Ok((
                None,
                format!("no progress: destination {to} fails its own check after the move"),
            ));
        }
    }
    Ok((Some(new_plan), String::new()))
}
