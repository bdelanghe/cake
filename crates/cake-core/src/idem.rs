//! The CI run on a tree, as a URI keyed by the git tree and never by the commit.
//!
//! cake makes commits again on every bake and serve while the trees stay the same, so a check
//! result keyed by commit is lost on a re-bake. A tree keeps its name:
//!
//! - the tree is a SWHID directory id, which is the git tree id unchanged:
//!   `swh:1:dir:<40 hex>`, with the qualifier `;origin=https://github.com/<owner>/<repo>` when the
//!   repository is known ([`tree_swhid`], [`tree_swhid_at`]);
//! - the check run on that tree is an idem.is id derived from natural keys, never minted:
//!   `https://idem.is/check/<owner>/<repo>/<check>/swh:1:dir:<40 hex>`, short form
//!   `idem:check/<owner>/<repo>/<check>/swh:1:dir:<40 hex>` ([`CheckOnTree`]).
//!
//! Concern: did. One check run (an Activity) is an instance of the check (an Operation) on the
//! repository (a Resource) and used the tree (an Entity): W3C PROV "Activity used Entity"; in-toto
//! and SLSA name the same subject with the digest type `gitTree`.
//!
//! Canonical form: owner and repository lowercase (GitHub's names are case-insensitive), the tree
//! id lowercase, the check name kept as GitHub has it (its `check_name` filter is exact) and
//! percent-encoded as one path segment (RFC 3986: everything but `A-Z a-z 0-9 - . _ ~` is `%XX`,
//! so `CI / test` is `CI%20%2F%20test`). Parsing takes either form, any case of hex digits in an
//! escape, and gives back the same [`CheckOnTree`], whose [`CheckOnTree::uri`] is canonical.
//!
//! The commit a run was reported on is only a locator: cake's record of what it served
//! ([`ServedTree`]) says which commits carried the tree.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// The idem.is form of every id: `https://idem.is/<kind>/<derived-id>`.
pub const IDEM_BASE: &str = "https://idem.is/";
/// The CURIE prefix that expands to [`IDEM_BASE`].
pub const IDEM_CURIE: &str = "idem:";
/// The idem.is kind of a check run on a tree.
pub const CHECK_KIND: &str = "check";
/// A SWHID of a directory (a git tree), before its 40 hex digits.
pub const SWHID_DIR: &str = "swh:1:dir:";

/// `t` as a git tree id: 40 hex digits, lowercased. Refused otherwise, so a short id (which can
/// name another tree later) or a commit-ish name never becomes an id.
pub fn tree_id(t: &str) -> Result<String> {
    if t.len() != 40 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("a tree id is 40 hex digits (a git tree sha), got {t:?}");
    }
    Ok(t.to_ascii_lowercase())
}

/// The tree as a SWHID directory id: `swh:1:dir:<tree>`.
pub fn tree_swhid(tree: &str) -> Result<String> {
    Ok(format!("{SWHID_DIR}{}", tree_id(tree)?))
}

/// The tree as a SWHID with the repository it was seen in:
/// `swh:1:dir:<tree>;origin=https://github.com/<owner>/<repo>`.
pub fn tree_swhid_at(tree: &str, repo: &str) -> Result<String> {
    let (o, r) = owner_repo(repo)?;
    Ok(format!(
        "{};origin=https://github.com/{o}/{r}",
        tree_swhid(tree)?
    ))
}

/// `owner/name` checked and lowercased: each part non-empty, GitHub's characters only
/// (`A-Z a-z 0-9 - . _`), and neither `.` nor `..`.
pub fn owner_repo(repo: &str) -> Result<(String, String)> {
    let Some((o, r)) = repo.split_once('/') else {
        bail!("a repository is owner/name, got {repo:?}");
    };
    Ok((github_name(o)?, github_name(r)?))
}

fn github_name(s: &str) -> Result<String> {
    let ok = !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
    if !ok {
        bail!("not a GitHub owner or repository name: {s:?}");
    }
    Ok(s.to_ascii_lowercase())
}

/// One check, by name, on one tree of one repository: what a check URI names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckOnTree {
    /// `owner/name`, lowercase
    pub repo: String,
    /// the check run's name as GitHub reports it (`name` of a check run)
    pub check: String,
    /// the git tree id, 40 lowercase hex digits
    pub tree: String,
}

impl CheckOnTree {
    /// Checked and put in canonical form (see the module).
    pub fn new(repo: &str, check: &str, tree: &str) -> Result<Self> {
        let (o, r) = owner_repo(repo)?;
        if check.is_empty() {
            bail!("a check has a name");
        }
        Ok(Self {
            repo: format!("{o}/{r}"),
            check: check.to_string(),
            tree: tree_id(tree)?,
        })
    }

    /// The derived id after the kind: `<owner>/<repo>/<check>/swh:1:dir:<tree>`.
    fn path(&self) -> String {
        format!(
            "{}/{}/{SWHID_DIR}{}",
            self.repo,
            enc(&self.check),
            self.tree
        )
    }

    /// `https://idem.is/check/<owner>/<repo>/<check>/swh:1:dir:<tree>`
    pub fn uri(&self) -> String {
        format!("{IDEM_BASE}{CHECK_KIND}/{}", self.path())
    }

    /// `idem:check/<owner>/<repo>/<check>/swh:1:dir:<tree>`, the same id.
    pub fn curie(&self) -> String {
        format!("{IDEM_CURIE}{CHECK_KIND}/{}", self.path())
    }

    /// The tree as a SWHID with this check's repository as its origin.
    pub fn tree_swhid(&self) -> String {
        format!(
            "{SWHID_DIR}{};origin=https://github.com/{}",
            self.tree, self.repo
        )
    }

    /// Either form back to what it names. Anything else (another kind, a short tree id, a commit
    /// in place of the tree, extra segments) is refused with the grammar.
    pub fn parse(s: &str) -> Result<Self> {
        let grammar = "a check URI is https://idem.is/check/<owner>/<repo>/<check>/swh:1:dir:<40 hex tree id> (or idem:check/...)";
        let rest = s
            .strip_prefix(IDEM_BASE)
            .or_else(|| s.strip_prefix(IDEM_CURIE))
            .and_then(|r| r.strip_prefix(CHECK_KIND))
            .and_then(|r| r.strip_prefix('/'));
        let Some(rest) = rest else {
            bail!("{grammar}, got {s:?}");
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let &[o, r, check, tree] = parts.as_slice() else {
            bail!("{grammar}, got {s:?}");
        };
        let Some(tree) = tree.strip_prefix(SWHID_DIR) else {
            bail!("{grammar}: the last segment names the tree as swh:1:dir:<40 hex>, got {tree:?}");
        };
        Self::new(&format!("{o}/{r}"), &dec(check)?, tree)
    }
}

/// Percent-encode `s` as one path segment: everything but RFC 3986's unreserved characters.
fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn dec(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()));
            let Some(h) = hex else {
                bail!("a bad percent escape in {s:?}");
            };
            out.push(u8::from_str_radix(h, 16)?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(out)?)
}

/// One slice cake served: the commit it pushed and that commit's tree. One JSON line each in the
/// serve state's [`SERVED_TREES`], appended as each slice is pushed, so the tree a check ran on
/// still finds its commits after a re-bake makes new ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedTree {
    /// `owner/name`
    pub repo: String,
    pub slice: String,
    pub branch: String,
    /// the commit pushed (a locator only)
    pub commit: String,
    /// its tree: the key
    pub tree: String,
    /// the commit's parent, the base the slice was baked on: with `tree`, the second key a
    /// `pull_request` run's merge depends on (the base tip it merged into may since have moved)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// The file in a serve state directory that holds the [`ServedTree`] lines.
pub const SERVED_TREES: &str = "served-trees.jsonl";

impl ServedTree {
    /// The record as one line, newline included.
    pub fn line(&self) -> Result<String> {
        Ok(format!("{}\n", serde_json::to_string(self)?))
    }
}

/// Every commit `text` (the [`SERVED_TREES`] lines) records for `tree` in `repo`, oldest first,
/// each once. A line that is not a record is skipped: one torn append loses only itself.
pub fn commits_with_tree(text: &str, repo: &str, tree: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in text.lines() {
        let Ok(r) = serde_json::from_str::<ServedTree>(l) else {
            continue;
        };
        if r.repo.eq_ignore_ascii_case(repo)
            && r.tree.eq_ignore_ascii_case(tree)
            && !out.iter().any(|c| c.eq_ignore_ascii_case(&r.commit))
        {
            out.push(r.commit.to_ascii_lowercase());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "e9e29f884e7647c40cfde1cf3450fc2915c1e585";
    const URI: &str = "https://idem.is/check/empathic/clax/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585";

    #[test]
    fn the_example_uri_is_derived_and_parsed_back() {
        let c = CheckOnTree::new("empathic/clax", "bazel", TREE).unwrap();
        assert_eq!(c.uri(), URI);
        assert_eq!(
            c.curie(),
            "idem:check/empathic/clax/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585"
        );
        assert_eq!(CheckOnTree::parse(URI).unwrap(), c);
        assert_eq!(CheckOnTree::parse(&c.curie()).unwrap(), c);
    }

    #[test]
    fn the_tree_is_a_swhid_directory_id_unchanged() {
        assert_eq!(tree_swhid(TREE).unwrap(), format!("swh:1:dir:{TREE}"));
        assert_eq!(
            tree_swhid_at(TREE, "Empathic/Clax").unwrap(),
            format!("swh:1:dir:{TREE};origin=https://github.com/empathic/clax")
        );
        let c = CheckOnTree::new("empathic/clax", "bazel", TREE).unwrap();
        assert_eq!(
            c.tree_swhid(),
            tree_swhid_at(TREE, "empathic/clax").unwrap()
        );
    }

    #[test]
    fn one_canonical_form_whatever_the_case() {
        let a = CheckOnTree::new("Empathic/CLAX", "bazel", &TREE.to_ascii_uppercase()).unwrap();
        assert_eq!(a.uri(), URI);
        let b = CheckOnTree::parse(
            "https://idem.is/check/EMPATHIC/clax/bazel/swh:1:dir:E9E29F884E7647C40CFDE1CF3450FC2915C1E585",
        )
        .unwrap();
        assert_eq!(b.uri(), URI);
    }

    #[test]
    fn a_check_name_is_one_encoded_segment() {
        let c = CheckOnTree::new("o/r", "CI / test (ubuntu)", TREE).unwrap();
        assert_eq!(
            c.uri(),
            format!("https://idem.is/check/o/r/CI%20%2F%20test%20%28ubuntu%29/swh:1:dir:{TREE}")
        );
        assert_eq!(
            CheckOnTree::parse(&c.uri()).unwrap().check,
            "CI / test (ubuntu)"
        );
        // lowercase hex in an escape reads the same
        let lower =
            format!("https://idem.is/check/o/r/CI%20%2f%20test%20%28ubuntu%29/swh:1:dir:{TREE}");
        assert_eq!(CheckOnTree::parse(&lower).unwrap(), c);
    }

    #[test]
    fn refused_with_the_grammar() {
        for bad in [
            // a commit-ish or a short id is never a tree
            "https://idem.is/check/o/r/bazel/swh:1:dir:e9e29f8",
            "https://idem.is/check/o/r/bazel/swh:1:rev:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "https://idem.is/check/o/r/bazel/e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            // another kind, a missing or extra segment, a bad name or escape
            "https://idem.is/commit/e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "https://idem.is/check/o/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "https://idem.is/check/o/r/x/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "https://idem.is/check/o/../bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "https://idem.is/check/o/r//swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "https://idem.is/check/o/r/a%2/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
            "http://idem.is/check/o/r/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585",
        ] {
            assert!(CheckOnTree::parse(bad).is_err(), "{bad}");
        }
        assert!(tree_id("g9e29f884e7647c40cfde1cf3450fc2915c1e585").is_err());
        assert!(owner_repo("o").is_err());
    }

    #[test]
    fn a_rebake_keeps_the_tree_and_adds_a_commit() {
        // clax #294: two commits, one tree
        let tree = "2f5a0761c2f8729d2b4fd5a929d1648f5cba9ec6";
        let rec = |commit: &str, tree: &str| ServedTree {
            repo: "empathic/clax".into(),
            slice: "pay".into(),
            branch: "pr/pay".into(),
            commit: commit.into(),
            tree: tree.into(),
            base: None,
        };
        let a = "32f48cea".repeat(5);
        let b = "9366a11a".repeat(5);
        let other = "1".repeat(40);
        let text = [
            rec(&a, tree).line().unwrap(),
            "{torn\n".to_string(),
            rec(&other, &"2".repeat(40)).line().unwrap(),
            rec(&b, tree).line().unwrap(),
            rec(&a, tree).line().unwrap(),
        ]
        .concat();
        assert_eq!(commits_with_tree(&text, "Empathic/Clax", tree), vec![a, b]);
        assert!(commits_with_tree(&text, "empathic/other", tree).is_empty());
    }
}
