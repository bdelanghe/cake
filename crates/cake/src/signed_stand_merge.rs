//! The merge form of a stand-push order: a wip that was stood by merging the default branch into it.
//!
//! The six-word stand-push replaces a wip's history and changes no content. This form does the
//! opposite: it keeps the whole history (the tip descends from what origin holds, so the push is a
//! plain fast-forward) and brings in new content. No tree can be held to an earlier one, so the
//! signed text itself says what changed, in numbers cake computes ([`check`]) when the order is
//! listed and again when it is carried out:
//!
//! ```text
//! cake stand-push <owner/repo> <wip branch> <old> <tip> merges <default> <its head> was 12 files +340 -20 now 13 files +342 -25 undone 0 beyond merge 2 commits 1
//! ```
//!
//! `was` is what the wip changed against main before, `now` what it changes against main at the tip.
//! `beyond merge` counts the files in which the tip is not simply git's own merge of `old` and main:
//! conflicts someone solved, and any other edit made on the way. `undone` counts those among them
//! that the wip had changed and that now hold main's version ([`Shown::undone`]). `commits` counts
//! the commits neither side had.
//!
//! The text is held byte for byte ([`parse`]) and to the length the signing prompt shows whole
//! ([`fits`]), so nothing in it can be out of the signer's sight.
//!
//! A binary that does not know this form finds no order in the text and sends nothing.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use cake_sign::GRANT_TEXT_MAX;

use super::{Order, Target, comment, have_commit, is_commit40, is_stand_branch, origin_is, reason_first, remote_head, run};

const WHO: &str = "signed-serve stand-push";

/// The size of one change: `git diff-tree --numstat`, summed.
#[derive(Clone, Debug, PartialEq)]
pub struct Size {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

impl std::fmt::Display for Size {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} files +{} -{}", self.files, self.added, self.removed)
    }
}

/// What the order's text says about the tip after its four stand-push words.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    /// origin's default branch, and the head of it the tip merges
    pub default: String,
    pub main: String,
    /// the wip's change against the default branch, at the old head and at the tip
    pub was: Size,
    pub now: Size,
    /// files the old head changed since its common commit with `main`, that hold `main`'s version
    /// (or are absent, as there) at the tip, and that git's own merge conflicts in or gives another
    /// version. Work that `main` itself took in or took back is not counted: git's merge says the
    /// same. Only a whole file's change is found: one dropped in part, or whose file `main` renamed,
    /// is counted by `beyond` alone.
    pub undone: usize,
    /// files in which the tip is not git's own merge of the old head and `main`
    pub beyond: usize,
    /// commits neither the old head nor `main` has
    pub commits: usize,
}

impl std::fmt::Display for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "merges {} {} was {} now {} undone {} beyond merge {} commits {}",
            self.default, self.main, self.was, self.now, self.undone, self.beyond, self.commits
        )
    }
}

/// The order's text.
fn text(repo: &str, branch: &str, lease: &str, tip: &str, shown: &Shown) -> String {
    format!("cake stand-push {repo} {branch} {lease} {tip} {shown}")
}

/// Refuses a text the Touch ID prompt cannot show whole: it would hide part of what is signed.
fn fits(text: &str) -> Result<()> {
    let n = text.chars().count();
    if n > GRANT_TEXT_MAX {
        bail!(
            "the order's text is {n} characters and the Touch ID prompt shows at most {GRANT_TEXT_MAX} whole: the repository or a branch name is too long for this form"
        );
    }
    Ok(())
}

/// The merge form in `text`, or `None` when it is not exactly it: every fixed word in its place,
/// every number written the one way cake writes it, one space between words and nothing around them.
pub(super) fn parse(text: &str) -> Option<Order> {
    let w: Vec<&str> = text.split(' ').collect();
    let [
        "cake", "stand-push", repo, branch, lease, tip,
        "merges", default, main,
        "was", was_files, "files", was_added, was_removed,
        "now", now_files, "files", now_added, now_removed,
        "undone", undone,
        "beyond", "merge", beyond,
        "commits", commits,
    ] = w.as_slice()
    else {
        return None;
    };
    // the four words both forms share, held to the same rules
    let Some(Order::StandPush { repo, branch, lease, tip }) =
        super::parse(&format!("cake stand-push {repo} {branch} {lease} {tip}"))
    else {
        return None;
    };
    if !is_stand_branch(default) || !is_commit40(main) || *main == lease || *main == tip {
        return None;
    }
    let size = |files: &str, added: &str, removed: &str| -> Option<Size> {
        Some(Size {
            files: files.parse().ok()?,
            added: added.strip_prefix('+')?.parse().ok()?,
            removed: removed.strip_prefix('-')?.parse().ok()?,
        })
    };
    let shown = Shown {
        default: default.to_string(),
        main: main.to_string(),
        was: size(was_files, was_added, was_removed)?,
        now: size(now_files, now_added, now_removed)?,
        undone: undone.parse().ok()?,
        beyond: beyond.parse().ok()?,
        commits: commits.parse().ok()?,
    };
    // one text per order, byte for byte: `012`, `+-3`, a tab or a line break inside a name is no order
    (self::text(&repo, &branch, &lease, &tip, &shown) == text).then_some(Order::StandPushMerge {
        repo,
        branch,
        lease,
        tip,
        shown,
    })
}

/// A tip every check holds, with what is needed to show it and to push it.
struct Checked {
    shown: Shown,
    /// the tip's tree is the old head's
    same: bool,
    /// the files `shown.beyond` counts, and those of them `shown.undone` counts
    beyond: BTreeSet<String>,
    undone: BTreeSet<String>,
    trunks: Vec<String>,
}

/// Every check of the merge form, in `t`'s clone against origin as it is now, and the numbers the
/// order's text carries. Run when the order is listed and again when it is carried out; it sends
/// nothing, and an `Err` is a refusal:
/// 1. the branch is a wip and no trunk; origin and GitHub both name `repo` (`origin_is`);
/// 2. the clone's history is whole and unedited: not shallow, no replace refs, no grafts file (each
///    could make git answer the questions below for a history origin does not have);
/// 3. origin holds exactly `lease` for the wip;
/// 4. `tip` descends from `lease`, and contains the head origin has for its default branch now;
/// 5. `tip` is a merge of exactly two parents: the first `lease` or a descendant of it, the second
///    that head. So a series ends in the merge, and nothing is added on top of it unseen;
/// 6. `lease` has work the default branch lacks, and one common commit with it to measure from;
/// 7. no commit the push adds (the default branch's own aside) carries a signature: a wip is
///    unsigned, what is served from it is signed;
/// 8. each of those commits is by, and committed by, someone who already has a commit on the wip.
///    An address is not proof of a person; this keeps a colleague's commits from being swept in.
///
/// The target's plan is not read, as for the first form: the trunks are the names always one,
/// GitHub's default branch and the clone's record of origin's.
fn check(t: &Target, repo: &str, branch: &str, lease: &str, tip: &str) -> Result<Checked> {
    let clone = t.clone.as_path();
    if !branch.starts_with("wip/") {
        bail!("{branch} is not a wip: a stand-push order pushes only a wip/* branch");
    }
    cake_core::trunk::refuse(WHO, branch, &[] as &[&str])?;
    let default = origin_is(t, repo)?;
    let trunks = cake_core::trunk::trunks(clone, "origin", &default, &default)?;
    cake_core::trunk::refuse(WHO, branch, &trunks)?;
    whole_history(clone)?;
    let held = remote_head(t, branch)?;
    if held.as_deref() != Some(lease) {
        bail!(
            "origin holds {} for {branch}, not the old head {lease}: it moved since the order was made",
            held.as_deref().unwrap_or("no branch")
        );
    }
    let Some(main) = remote_head(t, &default)? else {
        bail!("origin has no branch {default}, its default branch, so what the tip stands on cannot be checked");
    };
    for c in [lease, tip, main.as_str()] {
        have_commit(clone, c)?;
    }
    let contains = |a: &str, b: &str| cake_core::tree::is_ancestor(clone, b, a);
    if !contains(tip, lease) {
        bail!("{tip} does not descend from the old head {lease}: the push would not be a fast-forward");
    }
    if !contains(tip, &main) {
        bail!(
            "{tip} does not contain {main}, the head origin has for {default} now: main moved, or it was never merged; stand the wip again"
        );
    }
    let line = run(clone, "git", &["rev-list", "--parents", "-n", "1", tip])?;
    let parents: Vec<&str> = line.split_whitespace().skip(1).collect();
    let [first, second] = parents.as_slice() else {
        bail!("{tip} has {} parent(s): the tip must be the merge of {default} into the wip", parents.len());
    };
    if *second != main || !contains(first, lease) {
        bail!(
            "{tip} is not a merge of {default}'s head {main} into the wip: its first parent must be {lease} or descend from it, and its second must be {main}"
        );
    }
    let own = commits(clone, lease, &[&main])?;
    if own.is_empty() || contains(lease, &main) {
        bail!("{lease} and {default}'s head {main} do not diverge: there is nothing to stand by a merge");
    }
    let bases = run(clone, "git", &["merge-base", "--all", lease, &main]).unwrap_or_default();
    let bases: Vec<&str> = bases.lines().collect();
    let [base] = bases.as_slice() else {
        bail!(
            "{lease} and {main} have {} best common commits, not one, so the wip's change cannot be measured",
            bases.len()
        );
    };
    let mut known = BTreeSet::new();
    for c in &own {
        known.extend(header(clone, c)?.people);
    }
    let new = commits(clone, tip, &[lease, &main])?;
    for c in &new {
        let h = header(clone, c)?;
        if h.signed {
            bail!("{c}, which the push would add, is signed (a gpgsig header): a wip's commits are unsigned");
        }
        if let Some(who) = h.people.iter().find(|p| !known.contains(*p)) {
            bail!(
                "{c}, which the push would add, is by <{who}>, who has no commit on the wip yet: a stand adds only its owner's commits"
            );
        }
    }
    let (merged, conflicted) = cake_core::stand::github_merge(clone, lease, &main)?;
    let mut beyond: BTreeSet<String> = conflicted.into_iter().collect();
    beyond.extend(differing(clone, &merged, tip)?);
    // changed by the wip, not git's own merge, and no different from main at the tip
    let (touched, kept) = (differing(clone, base, lease)?, differing(clone, &main, tip)?);
    let undone: BTreeSet<String> =
        beyond.iter().filter(|p| touched.contains(*p) && !kept.contains(*p)).cloned().collect();
    let tree = |c: &str| {
        cake_core::tree::tree_of(clone, c).with_context(|| format!("read the tree of {c} in {}", clone.display()))
    };
    Ok(Checked {
        shown: Shown {
            was: size(clone, base, lease)?,
            now: size(clone, &main, tip)?,
            undone: undone.len(),
            beyond: beyond.len(),
            commits: new.len(),
            default,
            main,
        },
        same: tree(lease)? == tree(tip)?,
        beyond,
        undone,
        trunks,
    })
}

/// The files whose content or mode is not the same in `a` and `b`, those only one of them has
/// included.
fn differing(clone: &Path, a: &str, b: &str) -> Result<BTreeSet<String>> {
    let out = run(
        clone,
        "git",
        &["diff-tree", "-r", "-z", "--name-only", "--no-renames", "--ignore-submodules=none", a, b],
    )?;
    Ok(out.split('\0').filter(|p| !p.is_empty()).map(String::from).collect())
}

/// Refuses a clone in which git may answer ancestry from something other than the commits.
fn whole_history(clone: &Path) -> Result<()> {
    if run(clone, "git", &["rev-parse", "--is-shallow-repository"])?.trim() != "false" {
        bail!("{} is a shallow clone, so what the push adds cannot be read whole", clone.display());
    }
    if !run(clone, "git", &["for-each-ref", "--count=1", "refs/replace/"])?.trim().is_empty() {
        bail!("{} has replace refs, so the history read there may not be origin's", clone.display());
    }
    let grafts = run(clone, "git", &["rev-parse", "--git-path", "info/grafts"])?;
    if clone.join(grafts.trim()).exists() {
        bail!("{} has a grafts file, so the history read there may not be origin's", clone.display());
    }
    Ok(())
}

/// The commits `tip` has that none of `without` has.
fn commits(clone: &Path, tip: &str, without: &[&str]) -> Result<Vec<String>> {
    let without: Vec<String> = without.iter().map(|c| format!("^{c}")).collect();
    let mut args = vec!["rev-list", tip];
    args.extend(without.iter().map(String::as_str));
    Ok(run(clone, "git", &args)?.lines().map(String::from).collect())
}

/// What a commit's own header says: whether it carries a signature, and the addresses of its author
/// and committer, lowercase.
struct Header {
    signed: bool,
    people: BTreeSet<String>,
}

fn header(clone: &Path, c: &str) -> Result<Header> {
    let raw = run(clone, "git", &["cat-file", "commit", c])?;
    let mut h = Header { signed: false, people: BTreeSet::new() };
    for l in raw.lines().take_while(|l| !l.is_empty()) {
        // `gpgsig` and `gpgsig-sha256`; the signature's own lines start with a space
        h.signed |= l.starts_with("gpgsig");
        if l.starts_with("author ") || l.starts_with("committer ") {
            let address = l
                .rsplit_once('>')
                .and_then(|(l, _)| l.rsplit_once('<'))
                .with_context(|| format!("{c}: no address in {l:?}"))?
                .1;
            h.people.insert(address.to_ascii_lowercase());
        }
    }
    Ok(h)
}

/// The size of the change from `a` to `b`, by options no attribute or setting changes: every file
/// is counted as text, a rename as a removal and an addition.
fn size(clone: &Path, a: &str, b: &str) -> Result<Size> {
    let out = run(
        clone,
        "git",
        &[
            "diff-tree",
            "-r",
            "--numstat",
            "--text",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--diff-algorithm=myers",
            a,
            b,
        ],
    )?;
    let mut s = Size { files: 0, added: 0, removed: 0 };
    for l in out.lines() {
        let mut w = l.split('\t');
        let mut n = || w.next().and_then(|n| n.parse::<usize>().ok()).with_context(|| format!("git's numstat line {l:?}"));
        s.added += n()?;
        s.removed += n()?;
        s.files += 1;
    }
    Ok(s)
}

/// The order's text for `tip`, last, after `#` lines that say what signing it does and name the
/// files in which the tip is not git's own merge. An `Err` when a check fails: no order.
pub fn list(t: &Target, repo: &str, branch: &str, lease: &str, tip: &str) -> Result<Vec<String>> {
    let c = check(t, repo, branch, lease, tip)?;
    let s = &c.shown;
    let order = text(repo, branch, lease, tip, s);
    fits(&order)?;
    if !matches!(super::parse(&order), Some(Order::StandPushMerge { .. })) {
        bail!("{order:?} would not be read as an order, so there is none");
    }
    let mut out = vec![
        comment(&format!(
            "moves {branch} on {repo} from {lease} to {tip}, a merge of {} at {}: a fast-forward, so every commit of the old head stays",
            s.default, s.main
        )),
        comment(&format!(
            "its content {} the old head's; its change against {} was {} and is {}",
            if c.same { "is" } else { "differs from" },
            s.default,
            s.was,
            s.now
        )),
        comment(&format!(
            "in {} files the tip is not git's own merge (a conflict that was solved, or another edit), and in {} of them the wip's change is gone and {}'s version stands; read those before signing",
            s.beyond, s.undone, s.default
        )),
    ];
    out.extend(c.beyond.iter().map(|p| {
        comment(&format!("  {p}{}", if c.undone.contains(p) { " (undone)" } else { "" }))
    }));
    out.push(comment(&format!(
        "signed-serve checks all of it again and sends nothing when the wip, {} or a number moved",
        s.default
    )));
    out.push(order);
    Ok(out)
}

/// Carry out bobby's merge-form order in `t`'s clone; the reply. An `Err` is a refusal with nothing
/// sent: the text is too long to be shown whole, a check fails ([`check`]), or what it finds now is
/// not what the signed text says. An order whose tip origin already holds (its own push, answered
/// by a reply that was lost) is answered "already there".
///
/// When git reports a failed push, origin is read again before anything is said of it: the
/// connection can drop after origin took the push.
///
/// The push is git's, not the API's: the merge's trees and blobs are only in the clone. It goes
/// through `wip_push_args`, whose lease is the exact old head. Descent is checked first, so the
/// lease never lets anything be dropped: it only makes origin refuse when the wip moved after it
/// was read. The default branch can still move in that moment; the push is then a fast-forward onto
/// a head one step old, and the next stand catches up.
pub(super) fn carry_out(t: &Target, repo: &str, branch: &str, lease: &str, tip: &str, signed: &Shown) -> Result<String> {
    fits(&text(repo, branch, lease, tip, signed))?;
    if remote_head(t, branch)?.as_deref() == Some(tip) {
        origin_is(t, repo)?;
        return Ok(format!("{repo} {branch}: already there: origin holds {tip}, so there was nothing to push"));
    }
    let c = check(t, repo, branch, lease, tip)?;
    if c.shown != *signed {
        bail!("the signed order says `{signed}`, and it is now `{}`", c.shown);
    }
    let push = cake_core::trunk::wip_push_args(
        WHO,
        &cake_core::trunk::Push {
            remote: "origin",
            branch,
            lease,
            source: tip,
        },
        &c.trunks,
    )?;
    if let Err(e) = run(&t.clone, "git", &push.iter().map(String::as_str).collect::<Vec<_>>()) {
        let why: String = reason_first(&e).chars().take(300).collect();
        let unknown = |found: &str| {
            format!(
                "{repo} {branch}: it is unknown whether the push of {tip} arrived: git reported an error and {found}; look at the branch before ordering again. git said: {why}"
            )
        };
        return match remote_head(t, branch) {
            Ok(Some(c)) if c == tip => Ok(format!(
                "{repo} {branch}: already there: origin holds {tip}, though git reported an error for the push: {why}"
            )),
            Ok(Some(c)) if c == lease => bail!("origin still holds the old head {lease}; git said: {why}"),
            Ok(Some(c)) => Ok(unknown(&format!("origin now holds {c}, neither the old head nor the tip"))),
            Ok(None) => Ok(unknown("origin now has no such branch")),
            Err(_) => Ok(unknown("origin could not be read again")),
        };
    }
    // git accepted it, so it was made: the read-back only adds a warning
    let done = format!("{repo} {branch}: pushed {lease} -> {tip} (a fast-forward that merges {} {})", signed.default, signed.main);
    Ok(match remote_head(t, branch) {
        Ok(Some(c)) if c == tip => done,
        Ok(after) => format!(
            "{done}; warning: origin now holds {} for it, something moved it since",
            after.as_deref().unwrap_or("no branch")
        ),
        Err(e) => format!(
            "{done}; warning: origin could not be read back to confirm it ({})",
            reason_first(&e).chars().take(200).collect::<String>()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "1111111111111111111111111111111111111111";
    const TIP: &str = "2222222222222222222222222222222222222222";
    const MAIN: &str = "3333333333333333333333333333333333333333";

    fn order() -> String {
        format!(
            "cake stand-push o/r wip/bob {OLD} {TIP} merges main {MAIN} was 12 files +340 -20 now 13 files +342 -25 undone 0 beyond merge 2 commits 1"
        )
    }

    /// An ordinary order fits the signing prompt, with a long repository name and large numbers
    /// too; one character over is refused.
    #[test]
    fn a_merge_form_fits_the_signing_prompt_or_is_refused() {
        let long = order()
            .replace("o/r", "example-org/some-longer-service")
            .replace("wip/bob", "wip/bdelanghe")
            .replace("12 files +340 -20", "1234 files +123456 -98765")
            .replace("13 files +342 -25", "1235 files +123457 -98766")
            .replace("undone 0 beyond merge 2 commits 1", "undone 123 beyond merge 234 commits 345");
        assert_eq!((order().len(), long.len()), (240, 296));
        for ok in [order(), long.clone()] {
            assert!(super::super::parse(&ok).is_some(), "{ok}");
            assert!(fits(&ok).is_ok(), "{ok}");
        }
        let at = |n: usize| long.replace("wip/bdelanghe", &format!("wip/bdelanghe{}", "x".repeat(n - long.len())));
        assert!(fits(&at(GRANT_TEXT_MAX)).is_ok());
        let e = fits(&at(GRANT_TEXT_MAX + 1)).unwrap_err().to_string();
        assert!(e.contains("is 301 characters and the Touch ID prompt shows at most 300 whole"), "{e}");
    }

    /// Only the bytes cake writes are an order: white space that would push words out of the
    /// signer's sight is not read past.
    #[test]
    fn a_merge_form_with_other_white_space_is_not_an_order() {
        let ok = order();
        for bad in [
            ok.replacen(" was ", "  was ", 1),
            ok.replacen(" was ", &format!("{}was ", " ".repeat(400)), 1),
            ok.replacen(" was ", "\twas ", 1),
            ok.replacen(" was ", "\nwas ", 1),
            ok.replacen(" was ", " \r\n was ", 1),
            ok.replacen(" was ", "\u{a0}was ", 1),
            format!(" {ok}"),
            format!("{ok} "),
            format!("{ok}\n"),
        ] {
            assert_eq!(super::super::parse(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_merge_form_parses_and_is_bobbys_own() {
        let o = super::super::parse(&order()).unwrap();
        assert_eq!(o.repo(), "o/r");
        assert_eq!(o.bobbys_own(), Some("wip/bob"));
        assert_eq!(o.wip(), None);
        assert_eq!(
            o,
            Order::StandPushMerge {
                repo: "o/r".into(),
                branch: "wip/bob".into(),
                lease: OLD.into(),
                tip: TIP.into(),
                shown: Shown {
                    default: "main".into(),
                    main: MAIN.into(),
                    was: Size { files: 12, added: 340, removed: 20 },
                    now: Size { files: 13, added: 342, removed: 25 },
                    undone: 0,
                    beyond: 2,
                    commits: 1,
                },
            }
        );
        // the six words alone stay the first form
        assert!(matches!(
            super::super::parse(&format!("cake stand-push o/r wip/bob {OLD} {TIP}")),
            Some(Order::StandPush { .. })
        ));
    }

    #[test]
    fn a_malformed_merge_form_is_not_an_order() {
        let ok = order();
        for (from, to) in [
            // a word missing, added or changed
            (" commits 1", ""),
            (" commits 1", " commits 1 now"),
            ("merges main", "contains main"),
            (" undone 0", ""),
            ("undone 0", "undone none"),
            // a number written another way
            ("12 files", "012 files"),
            ("12 files", "+12 files"),
            ("+340", "340"),
            ("+340", "++340"),
            ("-20", "+20"),
            ("commits 1", "commits one"),
            // a branch that is no wip, a default branch that is one, an option, short or repeated ids
            ("wip/bob", "pr/x"),
            ("wip/bob", "wip/wip/bob"),
            ("merges main", "merges wip/x"),
            ("merges main", "merges --all"),
            (MAIN, &MAIN[..12]),
            (MAIN, OLD),
            (MAIN, TIP),
            (TIP, OLD),
            ("o/r", "o"),
        ] {
            let text = ok.replacen(from, to, 1);
            assert_ne!(text, ok, "{from}");
            assert_eq!(super::super::parse(&text), None, "{text}");
        }
    }
}
