//! Hunks of a text diff: what changed between two versions of a file, with ids.
//!
//! The hunk model, the three-line context and the `hunk-<sha256>` id are ported from jj-hunk
//! (<https://github.com/laulauland/jj-hunk>, MIT; see the crate's NOTICE). The line diff itself is
//! jj-lib's (`diff_presentation::diff_by_line`), not the `similar` crate jj-hunk uses, so hunk
//! boundaries can differ from jj-hunk's in edge cases.

use serde::Serialize;
use sha2::{Digest, Sha256};

use jj_lib::diff::DiffHunkKind;
use jj_lib::diff_presentation::{LineCompareMode, diff_by_line};

pub const HUNK_ID_PREFIX: &str = "hunk-";
const CONTEXT_LINES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineRange {
    pub start: usize,
    #[serde(rename = "lines")]
    pub length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HunkContext {
    #[serde(rename = "pre")]
    pub before: String,
    #[serde(rename = "post")]
    pub after: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HunkKind {
    Insert,
    Delete,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hunk {
    pub index: usize,
    /// `hunk-<sha256>`: binds the change AND its location (type, removed, added, context).
    pub id: String,
    #[serde(rename = "type")]
    pub kind: HunkKind,
    pub removed: String,
    pub added: String,
    #[serde(rename = "before")]
    pub before_range: LineRange,
    #[serde(rename = "after")]
    pub after_range: LineRange,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<HunkContext>,
}

impl Hunk {
    /// An id that survives rebases: `hunk-<sha256>` over the path and the changed lines only (no
    /// context, no line numbers), so the same edit keeps its id when what surrounds it moves.
    /// Two identical edits to one file share a `lines` id; `cake.lock` pins by it, `id` stays for
    /// jj-hunk compatibility.
    pub fn lines_id(&self, path: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"lines\0path\0");
        h.update(path.as_bytes());
        h.update(b"\0removed\0");
        h.update(self.removed.as_bytes());
        h.update(b"\0added\0");
        h.update(self.added.as_bytes());
        format!("{HUNK_ID_PREFIX}{}", hex(&h.finalize()))
    }
}

/// The text between hunks, or a hunk: a diff in order, so the two sides can be rebuilt.
#[derive(Debug, Clone)]
enum Seg {
    Same(String),
    Change(Hunk),
}

/// A file diff you can rebuild a version of.
#[derive(Debug, Clone)]
pub struct Diffed {
    segs: Vec<Seg>,
}

impl Diffed {
    pub fn new(before: &str, after: &str) -> Diffed {
        let before_lines = split_lines_with_endings(before);
        let diff = diff_by_line(
            [before.as_bytes(), after.as_bytes()],
            &LineCompareMode::Exact,
        );
        let (mut bline, mut aline) = (1usize, 1usize);
        let mut segs = Vec::new();
        let mut index = 0;
        for h in diff.hunks() {
            // text is checked as UTF-8 by the caller; a lossy copy only matters for non-UTF-8 input
            let left = String::from_utf8_lossy(h.contents[0].as_ref()).into_owned();
            let right = String::from_utf8_lossy(h.contents[1].as_ref()).into_owned();
            match h.kind {
                DiffHunkKind::Matching => {
                    let n = count_lines(&left);
                    bline += n;
                    aline += n;
                    segs.push(Seg::Same(left));
                }
                DiffHunkKind::Different => {
                    let (bn, an) = (count_lines(&left), count_lines(&right));
                    let before_range = LineRange {
                        start: bline,
                        length: bn,
                    };
                    let after_range = LineRange {
                        start: aline,
                        length: an,
                    };
                    let kind = match (left.is_empty(), right.is_empty()) {
                        (true, false) => HunkKind::Insert,
                        (false, true) => HunkKind::Delete,
                        _ => HunkKind::Replace,
                    };
                    let context = build_context(&before_lines, &before_range);
                    let id = compute_id(kind, &left, &right, context.as_ref());
                    segs.push(Seg::Change(Hunk {
                        index,
                        id,
                        kind,
                        removed: left,
                        added: right,
                        before_range,
                        after_range,
                        context,
                    }));
                    index += 1;
                    bline += bn;
                    aline += an;
                }
            }
        }
        Diffed { segs }
    }

    pub fn hunks(&self) -> Vec<&Hunk> {
        self.segs
            .iter()
            .filter_map(|s| match s {
                Seg::Change(h) => Some(h),
                Seg::Same(_) => None,
            })
            .collect()
    }

    /// The file with the hunks `take` says yes to applied and the rest left as in `before`.
    pub fn apply(&self, take: impl Fn(&Hunk) -> bool) -> String {
        let mut out = String::new();
        for s in &self.segs {
            match s {
                Seg::Same(t) => out.push_str(t),
                Seg::Change(h) => out.push_str(if take(h) { &h.added } else { &h.removed }),
            }
        }
        out
    }
}

/// Hunks between `before` and `after`.
pub fn hunks_of(before: &str, after: &str) -> Vec<Hunk> {
    Diffed::new(before, after)
        .hunks()
        .into_iter()
        .cloned()
        .collect()
}

/// `hunk-<hex>` from `hunk-<hex>`, `id:<hex>`, `sha:<hex>`, `sha256:<hex>` or bare hex.
pub fn normalize_hunk_id(value: &str) -> Option<String> {
    let t = value.trim();
    let hex = t
        .strip_prefix(HUNK_ID_PREFIX)
        .or_else(|| t.strip_prefix("id:"))
        .or_else(|| t.strip_prefix("sha:"))
        .or_else(|| t.strip_prefix("sha256:"))
        .unwrap_or(t);
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("{HUNK_ID_PREFIX}{}", hex.to_lowercase()))
}

fn compute_id(kind: HunkKind, removed: &str, added: &str, ctx: Option<&HunkContext>) -> String {
    let ty = match kind {
        HunkKind::Insert => "insert",
        HunkKind::Delete => "delete",
        HunkKind::Replace => "replace",
    };
    let mut h = Sha256::new();
    h.update(b"type\0");
    h.update(ty.as_bytes());
    h.update(b"\0removed\0");
    h.update(removed.as_bytes());
    h.update(b"\0added\0");
    h.update(added.as_bytes());
    h.update(b"\0context\0");
    if let Some(c) = ctx {
        h.update(c.before.as_bytes());
        h.update(b"\0");
        h.update(c.after.as_bytes());
    }
    format!("{HUNK_ID_PREFIX}{}", hex(&h.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn build_context(before_lines: &[&str], r: &LineRange) -> Option<HunkContext> {
    if before_lines.is_empty() {
        return None;
    }
    let start = r.start.saturating_sub(1).min(before_lines.len());
    let pre = before_lines
        .get(start.saturating_sub(CONTEXT_LINES)..start)
        .unwrap_or(&[]);
    let post_start = (start + r.length).min(before_lines.len());
    let post_end = (post_start + CONTEXT_LINES).min(before_lines.len());
    let post = before_lines.get(post_start..post_end).unwrap_or(&[]);
    if pre.is_empty() && post.is_empty() {
        return None;
    }
    Some(HunkContext {
        before: pre.concat(),
        after: post.concat(),
    })
}

fn split_lines_with_endings(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn count_lines(s: &str) -> usize {
    if s.is_empty() {
        return 0;
    }
    s.matches('\n').count() + usize::from(!s.ends_with('\n'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_one_hunk_with_ranges_context_and_a_stable_sha256_id() {
        let before = "one\nTwo\nthree\n";
        let after = "one\nTWO\nthree\n";
        let h = hunks_of(before, after);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].kind, HunkKind::Replace);
        assert_eq!(
            (h[0].removed.as_str(), h[0].added.as_str()),
            ("Two\n", "TWO\n")
        );
        assert_eq!(
            h[0].before_range,
            LineRange {
                start: 2,
                length: 1
            }
        );
        assert_eq!(
            h[0].after_range,
            LineRange {
                start: 2,
                length: 1
            }
        );
        let c = h[0].context.as_ref().unwrap();
        assert_eq!((c.before.as_str(), c.after.as_str()), ("one\n", "three\n"));
        let hex = h[0].id.strip_prefix(HUNK_ID_PREFIX).unwrap();
        assert_eq!(hex.len(), 64);
        assert_eq!(h, hunks_of(before, after), "deterministic");
    }

    #[test]
    fn insert_delete_and_replace_are_told_apart_and_indexed_in_order() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let after = "a\nB\nc\nd\ne\nf\nNEW\ng\n";
        let h = hunks_of(before, after);
        let kinds: Vec<_> = h.iter().map(|h| h.kind).collect();
        assert_eq!(
            kinds,
            [HunkKind::Replace, HunkKind::Insert, HunkKind::Delete]
        );
        assert_eq!(h.iter().map(|h| h.index).collect::<Vec<_>>(), [0, 1, 2]);
    }

    #[test]
    fn the_id_binds_the_content_and_the_place_but_lines_id_only_the_content() {
        let a = hunks_of("x\n1\ny\n", "x\n2\ny\n");
        let moved = hunks_of("w\nx\n1\ny\n", "w\nx\n2\ny\n");
        assert_ne!(a[0].id, moved[0].id, "context differs: a different place");
        assert_eq!(
            a[0].lines_id("f.rs"),
            moved[0].lines_id("f.rs"),
            "the same edit keeps its lines id"
        );
        assert_ne!(
            a[0].lines_id("f.rs"),
            a[0].lines_id("g.rs"),
            "path is in it"
        );
        let other = hunks_of("x\n1\ny\n", "x\n3\ny\n");
        assert_ne!(a[0].lines_id("f.rs"), other[0].lines_id("f.rs"));
    }

    #[test]
    fn applying_all_hunks_gives_after_and_none_gives_before_and_one_gives_in_between() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let after = "a\nB\nc\nd\ne\nf\nNEW\ng\n";
        let d = Diffed::new(before, after);
        assert_eq!(d.apply(|_| true), after);
        assert_eq!(d.apply(|_| false), before);
        let only_first = d.apply(|h| h.index == 0);
        assert_eq!(only_first, "a\nB\nc\nd\ne\nf\ng\nh\n");
    }

    #[test]
    fn a_missing_final_newline_and_empty_sides_are_handled() {
        assert_eq!(hunks_of("", "x\n").len(), 1);
        assert_eq!(hunks_of("x\n", "").len(), 1);
        assert!(hunks_of("same\n", "same\n").is_empty());
        let d = Diffed::new("a\nb", "a\nc");
        assert_eq!(d.apply(|_| true), "a\nc");
        assert_eq!(d.apply(|_| false), "a\nb");
        assert_eq!(hunks_of("a", "b")[0].before_range.length, 1);
    }

    #[test]
    fn normalize_accepts_every_prefix_and_refuses_junk() {
        let hex = "ab".repeat(32);
        for p in ["hunk-", "id:", "sha:", "sha256:", ""] {
            assert_eq!(
                normalize_hunk_id(&format!("{p}{}", hex.to_uppercase())).as_deref(),
                Some(format!("hunk-{hex}").as_str())
            );
        }
        for bad in ["", "hunk-", "hunk-xyz", "nope"] {
            assert_eq!(normalize_hunk_id(bad), None, "{bad:?}");
        }
    }
}
