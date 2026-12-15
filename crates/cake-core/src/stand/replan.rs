//! The plan a wip keeps in its own tree, carried over a stand.
//!
//! `path:+N-M` and `path:-N-M` name lines by number, so a stand moves what they point at: the added
//! lines' numbers are the wip's, the removed lines' the base's. A wip that keeps its plan and lock
//! (`cake/live/`) therefore left every stand with a plan that no longer iced. Here the line numbers
//! are followed through git's diff of each file, from the commits the lock was iced on to the stood
//! ones, the cake is iced again, and the plan and the lock are one commit on top of the stood wip,
//! which `cake ice --check` accepts (`lock::iced_below`).
//!
//! Nothing is guessed. When a selector starts or ends inside lines the stand changed, when a slice
//! landed (`cake sync` drops it), or when the result does not ice, the plan stays as it was and the
//! report says why; the stand itself is unaffected.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Opts, Report, commit_with, git, rev_opt, run_env, short};
use crate::cut::Cut;
use crate::diff::hunk_range;
use crate::lock::{self, Lock};
use crate::resolve::line_selector;

/// Where a wip keeps its plan when `--plan` names no file of its tree.
const LIVE: &str = "cake/live/pr.toml";

/// What became of the wip's own plan.
#[derive(Debug, Clone, Serialize)]
pub struct Replanned {
    pub plan: String,
    /// the plan was iced on the stood wip, and is committed on top of it with its lock
    pub iced: bool,
    /// each line selector that moved, `old -> new`
    pub moved: Vec<String>,
    /// why the plan was left as it was
    pub why: Option<String>,
}

/// The commit that carries the plan, and its tree.
pub(super) struct Carried {
    pub commit: String,
    pub tree: String,
}

/// Carry the plan in `new`'s tree onto `new`, the stood wip. `None`: the wip keeps no plan with a
/// lock beside it, so there is nothing to carry.
pub(super) fn carry(o: &Opts, r: &Report, new: &str) -> Option<(Replanned, Option<Carried>)> {
    let show = |p: &str| git(&o.repo, &["show", &format!("{new}:{p}")]).ok();
    let (plan, text, lock_path, was) = [o.plan.as_str(), LIVE].into_iter().find_map(|p| {
        let lock = match p.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/cake.lock"),
            None => "cake.lock".to_string(),
        };
        let (text, was) = (show(p)?, show(&lock)?);
        Some((p, text, lock, was))
    })?;
    let mut done = Replanned {
        plan: plan.to_string(),
        iced: false,
        moved: vec![],
        why: None,
    };
    match iced(o, r, new, plan, &text, &lock_path, &was) {
        Ok((c, moved)) => {
            done.iced = true;
            done.moved = moved;
            Some((done, Some(c)))
        }
        Err(e) => {
            done.why = Some(format!("{e:#}"));
            Some((done, None))
        }
    }
}

fn iced(
    o: &Opts,
    r: &Report,
    new: &str,
    plan: &str,
    text: &str,
    lock_path: &str,
    was: &str,
) -> Result<(Carried, Vec<String>)> {
    let repo = &o.repo;
    let was = Lock::parse(was)?;
    if was.plan_sha256 != format!("{:x}", Sha256::digest(text.as_bytes())) {
        bail!("the plan was edited after {lock_path} was iced, so its line numbers are of no known commit");
    }
    let cut = Cut::parse(text)?;
    if cut.by_commit() {
        bail!("the plan cuts by commit, and the stand made new commits");
    }
    let base = cut.meta.base.as_deref().unwrap_or("main");
    if ![base.to_string(), format!("{}/{base}", o.remote)]
        .iter()
        .any(|b| rev_opt(repo, b).as_deref() == Some(r.stand_tip.as_str()))
    {
        bail!("the plan's base {base} is not the stand {}", short(&r.stand_tip));
    }
    for c in [&was.base, &was.wip] {
        if rev_opt(repo, c).is_none() {
            bail!("{lock_path} was iced on {}, which this clone does not have", short(c));
        }
    }
    let (next, moved) = reanchor(text, &mut |path, added| {
        let (from, to) = if added {
            (was.wip.as_str(), new)
        } else {
            (was.base.as_str(), r.stand_tip.as_str())
        };
        hunks(repo, from, to, path)
    })?;
    let cut = Cut::parse(&next)?;
    let mut now = lock::ice(repo, &r.stand_tip, new, &next, &cut)
        .map_err(|why| anyhow!("it does not ice on the stood wip: {}", why.join("; ")))?;
    lock::stamp(&mut now, Some(&was), o.now);
    let msg = format!(
        "cake: the plan and its lock, iced on {}\n\n{} line selector(s) re-anchored by cake stand.\n",
        short(new),
        moved.len()
    );
    let c = commit_files(repo, new, &[(plan, &next), (lock_path, &now.to_toml())], &msg)?;
    if lock::iced_below(repo, &cut, &now, &c.commit).is_none() {
        bail!("{plan} and {lock_path} are not under [fridge] never, so committing them would change the cake");
    }
    Ok((c, moved))
}

/// A commit on `parent` with `files` written over its tree; no checkout and no index is touched.
fn commit_files(repo: &Path, parent: &str, files: &[(&str, &str)], msg: &str) -> Result<Carried> {
    let dir = tempfile::tempdir()?;
    let index = dir.path().join("index").to_string_lossy().to_string();
    let call = |args: &[&str], stdin: Option<&[u8]>| -> Result<String> {
        let out = run_env(repo, args, &[("GIT_INDEX_FILE", &index)], stdin)?;
        if !out.ok {
            bail!("git {}: {}", args[0], out.err.trim());
        }
        Ok(out.out.trim().to_string())
    };
    call(&["read-tree", parent], None)?;
    for (path, text) in files {
        let blob = call(&["hash-object", "-w", "--stdin"], Some(text.as_bytes()))?;
        let entry = format!("100644,{blob},{path}");
        call(&["update-index", "--add", "--cacheinfo", &entry], None)?;
    }
    let tree = call(&["write-tree"], None)?;
    let commit = commit_with(repo, &tree, &[parent], parent, msg)?;
    Ok(Carried { commit, tree })
}

/// One hunk of a `-U0` diff: (old start, old count, new start, new count).
type Hunk = (usize, usize, usize, usize);

fn hunks(repo: &Path, from: &str, to: &str, path: &str) -> Result<Vec<Hunk>> {
    let text = git(
        repo,
        &[
            "--literal-pathspecs",
            "diff",
            "-U0",
            "--inter-hunk-context=0",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            from,
            to,
            "--",
            path,
        ],
    )?;
    Ok(text.lines().filter_map(hunk_range).collect())
}

/// Where line `n` of the old file is in the new one; `None` when the diff changed that line.
fn follow(hs: &[Hunk], n: usize) -> Option<usize> {
    let (mut gone, mut come) = (0, 0);
    for &(a, k, _, m) in hs {
        // a hunk that only adds stands after line `a`; any other covers `a..a + k`
        let before = if k == 0 { n > a } else { n >= a + k };
        if !before {
            if k > 0 && n >= a {
                return None;
            }
            break;
        }
        gone += k;
        come += m;
    }
    Some(n + come - gone)
}

/// `text` with every quoted line selector moved to where its lines are now, and what moved.
/// Everything else, comments included, stays byte for byte. `hunks(path, added)` is the diff of the
/// side the selector numbers: the wip's for added lines, the base's for removed ones.
fn reanchor(
    text: &str,
    hunks: &mut dyn FnMut(&str, bool) -> Result<Vec<Hunk>>,
) -> Result<(String, Vec<String>)> {
    let mut read: HashMap<(String, bool), Vec<Hunk>> = HashMap::new();
    let (mut out, mut moved, mut lost) = (String::with_capacity(text.len()), vec![], vec![]);
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with('#') {
            out.push_str(line);
            continue;
        }
        for (i, part) in line.split('"').enumerate() {
            if i > 0 {
                out.push('"');
            }
            let Some((path, added, from, to)) = line_selector(part).filter(|_| i % 2 == 1) else {
                out.push_str(part);
                continue;
            };
            let hs = match read.entry((path.to_string(), added)) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(hunks(path, added)?),
            };
            let (Some(a), Some(b)) = (follow(hs, from), follow(hs, to)) else {
                lost.push(part.to_string());
                out.push_str(part);
                continue;
            };
            let sign = if added { '+' } else { '-' };
            let next = if (a, b) == (from, to) {
                part.to_string()
            } else if part.ends_with(&format!("{sign}{from}-{to}")) {
                format!("{path}:{sign}{a}-{b}")
            } else {
                format!("{path}:{sign}{a}")
            };
            if next != part {
                moved.push(format!("{part} -> {next}"));
            }
            out.push_str(&next);
        }
    }
    if !lost.is_empty() {
        bail!(
            "the stand changed the lines these selectors start or end on: {}",
            lost.join(", ")
        );
    }
    Ok((out, moved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_followed_past_added_and_removed_lines() {
        // 2 lines added after line 3; line 10 replaced by 3; lines 20-21 removed
        let hs = [(3, 0, 4, 2), (10, 1, 12, 3), (20, 2, 23, 0)];
        assert_eq!(follow(&hs, 3), Some(3));
        assert_eq!(follow(&hs, 4), Some(6));
        assert_eq!(follow(&hs, 9), Some(11));
        assert_eq!(follow(&hs, 10), None);
        assert_eq!(follow(&hs, 11), Some(15));
        assert_eq!(follow(&hs, 21), None);
        assert_eq!(follow(&hs, 22), Some(24));
    }

    #[test]
    fn only_quoted_line_selectors_move_and_a_new_number_is_never_moved_again() {
        // both sides of a.rs gain 2 lines at the top; b.rs is as it was
        let mut hunks = |p: &str, _: bool| -> Result<Vec<Hunk>> {
            Ok(if p == "a.rs" { vec![(0, 0, 1, 2)] } else { vec![] })
        };
        let text = "# was \"a.rs:+1\"\ntake = [\"a.rs:+1\", \"a.rs:+3-4\", \"b.rs:+1\", \"a.rs\"] # x\nhas = [\"a.rs:-7\"]\n";
        let (out, moved) = reanchor(text, &mut hunks).unwrap();
        assert_eq!(
            out,
            "# was \"a.rs:+1\"\ntake = [\"a.rs:+3\", \"a.rs:+5-6\", \"b.rs:+1\", \"a.rs\"] # x\nhas = [\"a.rs:-9\"]\n"
        );
        assert_eq!(
            moved,
            ["a.rs:+1 -> a.rs:+3", "a.rs:+3-4 -> a.rs:+5-6", "a.rs:-7 -> a.rs:-9"]
        );
    }

    #[test]
    fn a_selector_on_a_changed_line_is_named_not_guessed() {
        let mut hunks = |_: &str, _: bool| -> Result<Vec<Hunk>> { Ok(vec![(5, 1, 5, 1)]) };
        let e = reanchor("take = [\"a.rs:+5-8\"]\n", &mut hunks).unwrap_err();
        assert!(e.to_string().contains("a.rs:+5-8"), "{e}");
    }
}
