//! The CI run on a tree, as a URI keyed by the git tree and never by the commit.
//!
//! cake makes commits again on every bake and serve while the trees stay the same, so a check
//! result keyed by commit is lost on a re-bake. A tree keeps its name. Three ids, each derived from
//! natural keys and never minted:
//!
//! - the tree (the Entity a run used) is a SWHID directory id, the git tree id unchanged:
//!   `swh:1:dir:<40 hex>`, with `;origin=https://github.com/<owner>/<repo>` when the repository is
//!   known ([`tree_swhid`], [`tree_swhid_at`]);
//! - a workflow file is a SWHID content id, the git blob id unchanged, with the standard origin and
//!   path qualifiers: `swh:1:cnt:<40 hex>;origin=https://github.com/<owner>/<repo>;path=/.github/workflows/<file>`
//!   ([`workflow_swhid`]). The blob covers that one file, not the local actions and scripts it
//!   calls: those are in the tree;
//! - one check run on a tree, by the check (the Operation) and the tree:
//!   `https://idem.is/check/<owner>/<repo>/<check>/<job>/swh:1:dir:<40 hex>`, short form
//!   `idem:check/...` ([`CheckOnTree`]). `<check>` names where the check is defined:
//!   - a GitHub Actions job: the workflow's file name in `.github/workflows/` (GitHub reads no
//!     subdirectory there, so the name is the path), ending `.yml` or `.yaml`, e.g.
//!     `.../empathic/clax/ci.yml/bazel/swh:1:dir:...`. `<job>` is the check run's name, which is
//!     the job's name (its `name:`, else its id, with a matrix's ` (a, b)` suffix). The workflow is
//!     named by path, not by blob: the tree fixes the blob at that path, so a blob in the id would
//!     say nothing new and could disagree with the tree. The blob is the file's own id above;
//!   - any other check (an app's: Blacksmith's Proof, a commit status cake posts): `app:<slug>`,
//!     the GitHub App's slug, and `<job>` the check's name. Its definition is outside the tree.
//!
//! Concern: did. One check run (an Activity) is an instance of the check (an Operation: workflow
//! file plus job, or app plus name) on the repository (a Resource) and used the tree (an Entity):
//! W3C PROV "Activity used Entity"; in-toto and SLSA name the same subject with the digest type
//! `gitTree`.
//!
//! The tree is the one the run TESTED, which is not always the commit's: on `pull_request` GitHub
//! runs the merge of the head into the base tip (`refs/pull/N/merge`) and keeps neither that merge
//! nor the base tip it saw (`cake tree-checks` says how it counts runs).
//!
//! Canonical form: owner and repository lowercase (GitHub's names are case-insensitive), ids
//! lowercase, an app slug lowercase, the workflow file name and the job kept exactly (GitHub
//! matches them exactly). Workflow file and job are each percent-encoded as one path segment
//! (RFC 3986: everything but `A-Z a-z 0-9 - . _ ~` is `%XX`, so `CI / test` is `CI%20%2F%20test`);
//! `app:` stays as it is. Parsing takes either form and any case of hex in an escape, and gives
//! back the same [`CheckOnTree`], whose [`CheckOnTree::uri`] is canonical.
//!
//! The commit a run was reported on is only a locator: cake's record of what it served
//! ([`ServedTree`]) says which commits carried the tree, and the workflow blobs in it.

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
/// A SWHID of a content (a git blob), before its 40 hex digits.
pub const SWHID_CNT: &str = "swh:1:cnt:";
/// The one directory GitHub reads workflows from.
pub const WORKFLOWS: &str = ".github/workflows/";
/// The `<check>` segment of a check that is not an Actions job, before the app's slug.
pub const APP: &str = "app:";

/// `t` as a git object id: 40 hex digits, lowercased. Refused otherwise, so a short id (which can
/// name another object later) or a ref name never becomes an id.
pub fn object_id(t: &str) -> Result<String> {
    if t.len() != 40 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("a git object id is 40 hex digits, got {t:?}");
    }
    Ok(t.to_ascii_lowercase())
}

/// `t` as a git tree id ([`object_id`]).
pub fn tree_id(t: &str) -> Result<String> {
    object_id(t)
        .map_err(|_| anyhow::anyhow!("a tree id is 40 hex digits (a git tree sha), got {t:?}"))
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

/// A workflow file as a SWHID content id:
/// `swh:1:cnt:<blob>;origin=https://github.com/<owner>/<repo>;path=/.github/workflows/<file>`.
pub fn workflow_swhid(blob: &str, repo: &str, file: &str) -> Result<String> {
    let (o, r) = owner_repo(repo)?;
    let file = workflow_file(file)?;
    Ok(format!(
        "{SWHID_CNT}{};origin=https://github.com/{o}/{r};path=/{WORKFLOWS}{}",
        object_id(blob)?,
        // SWHID qualifier values escape `;` (and `%`) so the next qualifier still parses
        file.replace('%', "%25").replace(';', "%3B")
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

/// A workflow's file name: one name in `.github/workflows/` (a leading `.github/workflows/` is
/// taken off), ending `.yml` or `.yaml`, with no `/`.
pub fn workflow_file(f: &str) -> Result<String> {
    let f = f.strip_prefix('/').unwrap_or(f);
    let f = f.strip_prefix(WORKFLOWS).unwrap_or(f);
    if f.is_empty() || f.contains('/') || !(f.ends_with(".yml") || f.ends_with(".yaml")) {
        bail!("a workflow is a file name in {WORKFLOWS} ending .yml or .yaml, got {f:?}");
    }
    Ok(f.to_string())
}

/// Where a check is defined: the Operation's first half.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Defined {
    /// a GitHub Actions workflow: its file name in `.github/workflows/`, inside the tree
    Workflow(String),
    /// a GitHub App's own check (its slug): defined outside the tree
    App(String),
}

impl Defined {
    /// A workflow by file name ([`workflow_file`]).
    pub fn workflow(f: &str) -> Result<Self> {
        Ok(Self::Workflow(workflow_file(f)?))
    }

    /// An app by slug: lowercase letters, digits and `-`. `github-actions` is refused: an Actions
    /// job is named by its workflow file.
    pub fn app(slug: &str) -> Result<Self> {
        let s = slug.to_ascii_lowercase();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            bail!("not a GitHub App slug: {slug:?}");
        }
        if s == "github-actions" {
            bail!(
                "an Actions job is named by its workflow file (ci.yml/<job>), not app:github-actions"
            );
        }
        Ok(Self::App(s))
    }

    fn segment(&self) -> String {
        match self {
            Self::Workflow(f) => enc(f),
            Self::App(s) => format!("{APP}{s}"),
        }
    }

    fn parse(seg: &str) -> Result<Self> {
        let s = dec(seg)?;
        match s.strip_prefix(APP) {
            Some(slug) => Self::app(slug),
            None => Self::workflow(&s),
        }
    }
}

/// One check (workflow file plus job, or app plus name) on one tree of one repository: what a
/// check URI names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckOnTree {
    /// `owner/name`, lowercase
    pub repo: String,
    pub defined: Defined,
    /// the check run's name as GitHub reports it: an Actions job's name, or an app check's name
    pub job: String,
    /// the git tree id, 40 lowercase hex digits
    pub tree: String,
}

impl CheckOnTree {
    /// Checked and put in canonical form (see the module).
    pub fn new(repo: &str, defined: Defined, job: &str, tree: &str) -> Result<Self> {
        let (o, r) = owner_repo(repo)?;
        if job.is_empty() {
            bail!("a check names its job (the check run's name)");
        }
        Ok(Self {
            repo: format!("{o}/{r}"),
            defined,
            job: job.to_string(),
            tree: tree_id(tree)?,
        })
    }

    /// The derived id after the kind: `<owner>/<repo>/<check>/<job>/swh:1:dir:<tree>`.
    fn path(&self) -> String {
        format!(
            "{}/{}/{}/{SWHID_DIR}{}",
            self.repo,
            self.defined.segment(),
            enc(&self.job),
            self.tree
        )
    }

    /// `https://idem.is/check/<owner>/<repo>/<check>/<job>/swh:1:dir:<tree>`
    pub fn uri(&self) -> String {
        format!("{IDEM_BASE}{CHECK_KIND}/{}", self.path())
    }

    /// `idem:check/<owner>/<repo>/<check>/<job>/swh:1:dir:<tree>`, the same id.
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

    /// Either form back to what it names. Anything else (another kind, the old form without a
    /// job, a short tree id, a commit in place of the tree, extra segments) is refused with the
    /// grammar.
    pub fn parse(s: &str) -> Result<Self> {
        let grammar = "a check URI is https://idem.is/check/<owner>/<repo>/<workflow file>/<job>/swh:1:dir:<40 hex tree id>, or .../app:<slug>/<check name>/swh:1:dir:<tree> for a check that is not an Actions job (or idem:check/...)";
        let rest = s
            .strip_prefix(IDEM_BASE)
            .or_else(|| s.strip_prefix(IDEM_CURIE))
            .and_then(|r| r.strip_prefix(CHECK_KIND))
            .and_then(|r| r.strip_prefix('/'));
        let Some(rest) = rest else {
            bail!("{grammar}, got {s:?}");
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let &[o, r, defined, job, tree] = parts.as_slice() else {
            bail!("{grammar}, got {s:?}");
        };
        let Some(tree) = tree.strip_prefix(SWHID_DIR) else {
            bail!("{grammar}: the last segment names the tree as swh:1:dir:<40 hex>, got {tree:?}");
        };
        Self::new(
            &format!("{o}/{r}"),
            Defined::parse(defined)?,
            &dec(job)?,
            tree,
        )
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

/// One workflow file in a served commit's tree: its name in `.github/workflows/` and its blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowBlob {
    pub file: String,
    pub blob: String,
}

/// The workflow files of `git ls-tree <commit> .github/workflows/` output
/// (`<mode> blob <sha>\t<path>` lines): regular `.yml` and `.yaml` blobs directly in the
/// directory, by name. Anything else (a subdirectory, a symlink, another extension) is not a
/// workflow GitHub runs.
pub fn workflow_blobs(ls_tree: &str) -> Vec<WorkflowBlob> {
    let mut out: Vec<WorkflowBlob> = ls_tree
        .lines()
        .filter_map(|l| {
            let (meta, path) = l.split_once('\t')?;
            let mut m = meta.split_whitespace();
            let (mode, kind, sha) = (m.next()?, m.next()?, m.next()?);
            if kind != "blob" || !matches!(mode, "100644" | "100755") {
                return None;
            }
            let file = workflow_file(path.strip_prefix(WORKFLOWS)?).ok()?;
            Some(WorkflowBlob {
                file,
                blob: object_id(sha).ok()?,
            })
        })
        .collect();
    out.sort_by(|a, b| a.file.cmp(&b.file));
    out
}

/// One slice cake served: the commit it pushed, that commit's tree and its workflow blobs. One
/// JSON line each in the serve state's [`SERVED_TREES`], appended as each slice is pushed, so the
/// tree a check ran on still finds its commits after a re-bake makes new ones, and "the same
/// workflow on other trees" and "did the workflow change between runs" can be answered.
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
    /// the workflow files in `tree` (`.github/workflows/*.yml`), by name
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<WorkflowBlob>,
}

/// The file in a serve state directory that holds the [`ServedTree`] lines.
pub const SERVED_TREES: &str = "served-trees.jsonl";

impl ServedTree {
    /// The record as one line, newline included.
    pub fn line(&self) -> Result<String> {
        Ok(format!("{}\n", serde_json::to_string(self)?))
    }
}

/// Every record in `text` (the [`SERVED_TREES`] lines) of `tree` in `repo`, oldest first, one per
/// commit. A line that is not a record is skipped: one torn append loses only itself.
pub fn served_with_tree(text: &str, repo: &str, tree: &str) -> Vec<ServedTree> {
    let mut out: Vec<ServedTree> = vec![];
    for l in text.lines() {
        let Ok(mut r) = serde_json::from_str::<ServedTree>(l) else {
            continue;
        };
        r.commit = r.commit.to_ascii_lowercase();
        if r.repo.eq_ignore_ascii_case(repo)
            && r.tree.eq_ignore_ascii_case(tree)
            && !out.iter().any(|c| c.commit == r.commit)
        {
            out.push(r);
        }
    }
    out
}

/// Every commit `text` records for `tree` in `repo`, oldest first, each once.
pub fn commits_with_tree(text: &str, repo: &str, tree: &str) -> Vec<String> {
    served_with_tree(text, repo, tree)
        .into_iter()
        .map(|r| r.commit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "e9e29f884e7647c40cfde1cf3450fc2915c1e585";
    const BLOB: &str = "bdeb624d46ce69e0da0c2d338037a749a369c74c";
    const URI: &str = "https://idem.is/check/empathic/clax/ci.yml/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585";

    fn ci() -> Defined {
        Defined::workflow("ci.yml").unwrap()
    }

    #[test]
    fn the_example_uri_is_derived_and_parsed_back() {
        let c = CheckOnTree::new("empathic/clax", ci(), "bazel", TREE).unwrap();
        assert_eq!(c.uri(), URI);
        assert_eq!(
            c.curie(),
            "idem:check/empathic/clax/ci.yml/bazel/swh:1:dir:e9e29f884e7647c40cfde1cf3450fc2915c1e585"
        );
        assert_eq!(CheckOnTree::parse(URI).unwrap(), c);
        assert_eq!(CheckOnTree::parse(&c.curie()).unwrap(), c);
        // the workflow named by its path in the repository reads as its file name
        let p = Defined::workflow(".github/workflows/ci.yml").unwrap();
        assert_eq!(
            CheckOnTree::new("empathic/clax", p, "bazel", TREE).unwrap(),
            c
        );
    }

    #[test]
    fn an_app_check_is_named_by_its_slug() {
        let c = CheckOnTree::new(
            "empathic/clax",
            Defined::app("Blacksmith").unwrap(),
            "Proof",
            TREE,
        )
        .unwrap();
        let uri =
            format!("https://idem.is/check/empathic/clax/app:blacksmith/Proof/swh:1:dir:{TREE}");
        assert_eq!(c.uri(), uri);
        assert_eq!(CheckOnTree::parse(&uri).unwrap(), c);
        assert_eq!(
            CheckOnTree::parse(&uri.replace("app:", "app%3A")).unwrap(),
            c
        );
        assert!(Defined::app("github-actions").is_err());
        assert!(Defined::app("a b").is_err());
    }

    #[test]
    fn the_tree_and_the_workflow_file_have_their_own_ids() {
        assert_eq!(tree_swhid(TREE).unwrap(), format!("swh:1:dir:{TREE}"));
        assert_eq!(
            tree_swhid_at(TREE, "Empathic/Clax").unwrap(),
            format!("swh:1:dir:{TREE};origin=https://github.com/empathic/clax")
        );
        let c = CheckOnTree::new("empathic/clax", ci(), "bazel", TREE).unwrap();
        assert_eq!(
            c.tree_swhid(),
            tree_swhid_at(TREE, "empathic/clax").unwrap()
        );
        assert_eq!(
            workflow_swhid(BLOB, "empathic/clax", "ci.yml").unwrap(),
            "swh:1:cnt:bdeb624d46ce69e0da0c2d338037a749a369c74c;origin=https://github.com/empathic/clax;path=/.github/workflows/ci.yml"
        );
        assert!(workflow_swhid(&BLOB[..12], "empathic/clax", "ci.yml").is_err());
    }

    #[test]
    fn one_canonical_form_whatever_the_case() {
        let a =
            CheckOnTree::new("Empathic/CLAX", ci(), "bazel", &TREE.to_ascii_uppercase()).unwrap();
        assert_eq!(a.uri(), URI);
        let b = CheckOnTree::parse(
            "https://idem.is/check/EMPATHIC/clax/ci.yml/bazel/swh:1:dir:E9E29F884E7647C40CFDE1CF3450FC2915C1E585",
        )
        .unwrap();
        assert_eq!(b.uri(), URI);
    }

    #[test]
    fn a_job_name_is_one_encoded_segment() {
        let c = CheckOnTree::new("o/r", ci(), "CI / test (ubuntu)", TREE).unwrap();
        assert_eq!(
            c.uri(),
            format!(
                "https://idem.is/check/o/r/ci.yml/CI%20%2F%20test%20%28ubuntu%29/swh:1:dir:{TREE}"
            )
        );
        assert_eq!(
            CheckOnTree::parse(&c.uri()).unwrap().job,
            "CI / test (ubuntu)"
        );
        // lowercase hex in an escape reads the same
        let lower = format!(
            "https://idem.is/check/o/r/ci.yml/CI%20%2f%20test%20%28ubuntu%29/swh:1:dir:{TREE}"
        );
        assert_eq!(CheckOnTree::parse(&lower).unwrap(), c);
    }

    #[test]
    fn refused_with_the_grammar() {
        let t = TREE;
        for bad in [
            // a commit-ish or a short id is never a tree
            format!(
                "https://idem.is/check/o/r/ci.yml/bazel/swh:1:dir:{}",
                &t[..7]
            ),
            format!("https://idem.is/check/o/r/ci.yml/bazel/swh:1:rev:{t}"),
            format!("https://idem.is/check/o/r/ci.yml/bazel/{t}"),
            // the old form, with no workflow or app
            format!("https://idem.is/check/o/r/bazel/swh:1:dir:{t}"),
            // a workflow that is not a .yml or .yaml file name, an app GitHub Actions is
            format!("https://idem.is/check/o/r/ci/bazel/swh:1:dir:{t}"),
            format!("https://idem.is/check/o/r/sub%2Fci.yml/bazel/swh:1:dir:{t}"),
            format!("https://idem.is/check/o/r/app:github-actions/bazel/swh:1:dir:{t}"),
            // another kind, an extra segment, a bad name, an empty job, a bad escape
            format!("https://idem.is/commit/{t}"),
            format!("https://idem.is/check/o/r/x/ci.yml/bazel/swh:1:dir:{t}"),
            format!("https://idem.is/check/o/../ci.yml/bazel/swh:1:dir:{t}"),
            format!("https://idem.is/check/o/r/ci.yml//swh:1:dir:{t}"),
            format!("https://idem.is/check/o/r/ci.yml/a%2/swh:1:dir:{t}"),
            format!("http://idem.is/check/o/r/ci.yml/bazel/swh:1:dir:{t}"),
        ] {
            assert!(CheckOnTree::parse(&bad).is_err(), "{bad}");
        }
        assert!(tree_id("g9e29f884e7647c40cfde1cf3450fc2915c1e585").is_err());
        assert!(owner_repo("o").is_err());
    }

    #[test]
    fn workflow_blobs_are_the_yaml_files_directly_in_the_directory() {
        let ls = format!(
            "100644 blob {BLOB}\t.github/workflows/ci.yml\n\
             100644 blob {}\t.github/workflows/README.md\n\
             040000 tree {}\t.github/workflows/sub\n\
             120000 blob {}\t.github/workflows/link.yml\n\
             100755 blob {}\t.github/workflows/a.yaml\n",
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(40),
            "4".repeat(40)
        );
        assert_eq!(
            workflow_blobs(&ls),
            vec![
                WorkflowBlob {
                    file: "a.yaml".into(),
                    blob: "4".repeat(40)
                },
                WorkflowBlob {
                    file: "ci.yml".into(),
                    blob: BLOB.into()
                },
            ]
        );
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
            workflows: vec![WorkflowBlob {
                file: "ci.yml".into(),
                blob: BLOB.into(),
            }],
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
        let served = served_with_tree(&text, "Empathic/Clax", tree);
        assert_eq!(served[0].workflows[0].blob, BLOB);
        assert_eq!(commits_with_tree(&text, "Empathic/Clax", tree), vec![a, b]);
        assert!(commits_with_tree(&text, "empathic/other", tree).is_empty());
        // a line from before workflows and base were recorded still reads
        let old = format!(
            "{{\"repo\":\"empathic/clax\",\"slice\":\"s\",\"branch\":\"pr/s\",\"commit\":\"{}\",\"tree\":\"{tree}\"}}\n",
            "5".repeat(40)
        );
        assert!(
            served_with_tree(&old, "empathic/clax", tree)[0]
                .workflows
                .is_empty()
        );
    }
}
