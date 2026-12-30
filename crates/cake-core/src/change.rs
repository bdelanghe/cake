//! A slice's change claim, proven against its diff (Bobby, 2026-12-18: cake derives from the qual
//! before the implementation). The type is the intent's `change:<type>` tag ([`crate::qual::claim`]);
//! the diff never chooses it. This module only answers whether the diff stays inside what the
//! claim allows.
//!
//! A domain is a named selector in the repo's own registry, under the reserved group `change`:
//! `change.docs` and `change.test` today. cake hard-codes none of their places. Each changed line
//! of `base..head` is put in a domain by the places of that name: an added line by the places at
//! the head, a removed line by the places at the base. Every line must also be inside the claim's
//! subject: the registry name the intent is about, with the names under it (`pay` holds
//! `pay.refund`), or, when the registry has no such name, the file the subject names.
//!
//! The slice's own quality records and selectors (`.qual`, `.qualifier-names.json`, and a
//! `<file>.qual` whose changed lines are all annotations) are the claim, not the change, and are
//! left out, as the PR body leaves them out of `Touches`.
//!
//! Only `docs` and `test` claims are proven here, statically. Every other type is proven by test
//! runs (base tests on head code, head tests on base code, a benchmark), which are not built yet.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::diff::{Unit, lines};
use crate::names::{self, Names, Places};
use crate::qual::Claim;

/// The domain of documentation: comments, prose and doc files.
pub const DOCS: &str = "change.docs";
/// The domain of tests.
pub const TEST: &str = "change.test";

/// The domain every line of a claimed type must fall in; `None` for a type cake proves by runs.
pub fn domain_of(change: &str) -> Option<&'static str> {
    match change {
        "docs" => Some(DOCS),
        "test" => Some(TEST),
        _ => None,
    }
}

/// One changed line of `base..head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// its path: at the head when added, at the base when removed (a rename's source)
    pub path: String,
    /// added at the head, or removed from the base
    pub added: bool,
    /// its 1-based line number on its side; 0 for a change of the whole file (binary, rename or
    /// mode only, an empty file)
    pub n: usize,
}

/// Whether `path` is a directory's quality records or the selector registry: the claim, not the
/// change.
fn is_record(path: &str) -> bool {
    path == names::FILE || path == ".qual" || path.ends_with("/.qual")
}

/// The changed lines of `units`, records left out.
pub fn changed(units: &[Unit]) -> Vec<Changed> {
    let records = crate::qual::record_files(units);
    let mut out = vec![];
    for u in units {
        let old = crate::tree::TextFile::of(u).old;
        if records.contains(&u.path) || (is_record(&u.path) && is_record(&old)) {
            continue;
        }
        let ls = lines(u);
        if ls.is_empty() {
            out.push(Changed { path: u.path.clone(), added: true, n: 0 });
        }
        for l in ls {
            let path = if l.added { u.path.clone() } else { old.clone() };
            out.push(Changed { path, added: l.added, n: l.n });
        }
    }
    out
}

/// The places of some names at one commit: their line ranges, and the files a `file` selector
/// takes whole.
#[derive(Debug, Clone, Default)]
struct Scope {
    lines: Vec<(String, usize, usize)>,
    files: Vec<String>,
}

impl Scope {
    fn of<'a>(ps: impl IntoIterator<Item = &'a Places>) -> Scope {
        let mut s = Scope::default();
        for p in ps {
            s.lines.extend(p.places.iter().cloned());
            for f in &p.selectors {
                if f.kind == "file" && !f.places.is_empty() {
                    s.files.push(f.path.clone());
                }
                s.lines.extend(f.matches.iter().map(|m| (m.file.clone(), m.start_line, m.end_line)));
            }
        }
        s
    }

    /// A whole file's change is inside only when the whole file is.
    fn holds(&self, c: &Changed) -> bool {
        self.files.contains(&c.path)
            || (c.n > 0 && self.lines.iter().any(|(f, a, b)| *f == c.path && *a <= c.n && c.n <= *b))
    }
}

/// The scope a name gives: the name and every name under it.
fn named<'a>(names: &'a Names, name: &str) -> Vec<&'a Places> {
    let under = format!("{name}.");
    names
        .iter()
        .filter(|(n, _)| *n == name || n.starts_with(&under))
        .map(|(_, p)| p)
        .collect()
}

/// The lines outside one scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outside {
    /// what they are outside of: a domain name, or `subject <name>`
    pub of: String,
    /// how many changed lines are outside
    pub count: usize,
    /// those lines as `path:+N-M` / `path:-N-M` runs (`path` alone for a whole file)
    pub runs: Vec<String>,
}

/// A static check of a claim against a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Proof {
    /// every one of `lines` changed lines is inside the subject and the claim's domain
    Holds { lines: usize },
    /// some are not: the subject's lines first, then the domain's
    Outside(Vec<Outside>),
    /// the registry does not declare the domain the claim needs, so nothing can be proven
    Undeclared { domain: String },
    /// the slice changes no line but records
    Empty,
}

fn runs(lines: &[&Changed]) -> Vec<String> {
    let whole: Vec<String> = lines.iter().filter(|c| c.n == 0).map(|c| c.path.clone()).collect();
    let mut at: Vec<(&str, bool, usize)> =
        lines.iter().filter(|c| c.n > 0).map(|c| (c.path.as_str(), c.added, c.n)).collect();
    at.sort_unstable();
    whole.into_iter().chain(crate::resolve::runs(at)).collect()
}

/// Whether every line of `lines` is inside `claim`'s subject and inside `domain`, by the names
/// resolved at the base (`at_base`, for removed lines) and at the head (`at_head`, for added ones).
pub fn prove(claim: &Claim, domain: &str, at_base: &Names, at_head: &Names, lines: &[Changed]) -> Proof {
    if !at_head.contains_key(domain) && !at_base.contains_key(domain) {
        return Proof::Undeclared { domain: domain.into() };
    }
    if lines.is_empty() {
        return Proof::Empty;
    }
    let subject = |names: &Names| {
        let ps = named(names, &claim.subject);
        if ps.is_empty() {
            // no such name: the subject is a path (a `:42` span taken off)
            let file = claim.subject.split(':').next().unwrap_or("").to_string();
            Scope { lines: vec![], files: vec![file] }
        } else {
            Scope::of(ps)
        }
    };
    let dom = |names: &Names| Scope::of(names.get(domain));
    let scopes = [
        (format!("subject {}", claim.subject), subject(at_base), subject(at_head)),
        (domain.to_string(), dom(at_base), dom(at_head)),
    ];
    let mut out = vec![];
    for (of, base, head) in scopes {
        let bad: Vec<&Changed> = lines
            .iter()
            .filter(|c| {
                let scope = if c.added { &head } else { &base };
                !scope.holds(c)
            })
            .collect();
        if !bad.is_empty() {
            out.push(Outside { of, count: bad.len(), runs: runs(&bad) });
        }
    }
    if out.is_empty() { Proof::Holds { lines: lines.len() } } else { Proof::Outside(out) }
}

/// [`prove`] on `units`, the diff of `parent..commit` of `repo` ([`crate::tree::units`]), with
/// the registry `target` names (the legacy `.qualifier-names.json` at each commit when it names
/// none), for a claim whose type has a domain; `None` for a type cake proves by runs, read before
/// any name is resolved.
pub fn prove_units(
    repo: &Path,
    target: Option<&str>,
    claim: &Claim,
    parent: &str,
    commit: &str,
    units: &[Unit],
) -> Result<Option<Proof>> {
    let Some(domain) = claim.change.as_deref().and_then(domain_of) else {
        return Ok(None);
    };
    let at_base = names::resolve_for(target, repo, parent)?;
    let at_head = names::resolve_for(target, repo, commit)?;
    Ok(Some(prove(claim, domain, &at_base, &at_head, &changed(units))))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = r#"{
      "change": {
        "docs": { "$value": [ {"type":"file","path":"docs/pay.md"}, {"type":"quote","path":"src/pay.rs","exact":"/// Pays."} ] },
        "test": { "$value": [ {"type":"file","path":"tests/pay.rs"} ] }
      },
      "pay": {
        "code": { "$value": [ {"type":"file","path":"src/pay.rs"} ] },
        "docs": { "$value": [ {"type":"file","path":"docs/pay.md"} ] },
        "tests": { "$value": [ {"type":"file","path":"tests/pay.rs"} ] }
      }
    }"#;

    fn registry() -> Names {
        names::resolve_with(REGISTRY, |p| {
            Some(
                match p {
                    "docs/pay.md" => "# Pay\nIt pays.\nRefunds too.\n",
                    "src/pay.rs" => "/// Pays.\npub fn pay() {}\n",
                    "tests/pay.rs" => "#[test]\nfn pays() {}\n",
                    _ => return None,
                }
                .to_string(),
            )
        })
        .unwrap()
    }

    fn claim(change: &str, subject: &str) -> Claim {
        Claim {
            intent: "int1".into(),
            subject: subject.into(),
            change: Some(change.into()),
            breaking: false,
            title: None,
            target: None,
        }
    }

    fn add(path: &str, n: usize) -> Changed {
        Changed { path: path.into(), added: true, n }
    }

    #[test]
    fn a_docs_claim_holds_when_every_line_is_docs_inside_the_subject() {
        let n = registry();
        let lines = [add("docs/pay.md", 2), add("docs/pay.md", 3), add("src/pay.rs", 1)];
        assert_eq!(prove(&claim("docs", "pay"), DOCS, &n, &n, &lines), Proof::Holds { lines: 3 });
    }

    #[test]
    fn a_line_outside_the_domain_or_the_subject_is_named() {
        let n = registry();
        // a code line in a docs claim
        let lines = [add("docs/pay.md", 2), add("src/pay.rs", 2)];
        assert_eq!(
            prove(&claim("docs", "pay"), DOCS, &n, &n, &lines),
            Proof::Outside(vec![Outside { of: DOCS.into(), count: 1, runs: vec!["src/pay.rs:+2".into()] }])
        );
        // docs lines, but the subject is only pay.tests
        let lines = [add("docs/pay.md", 1), add("docs/pay.md", 2)];
        assert_eq!(
            prove(&claim("docs", "pay.tests"), DOCS, &n, &n, &lines),
            Proof::Outside(vec![Outside {
                of: "subject pay.tests".into(),
                count: 2,
                runs: vec!["docs/pay.md:+1-2".into()],
            }])
        );
        // a test claim with a doc line: test lines alone hold it
        let lines = [add("tests/pay.rs", 2), add("docs/pay.md", 1)];
        let Proof::Outside(o) = prove(&claim("test", "pay"), TEST, &n, &n, &lines) else { panic!() };
        assert_eq!(o[0].runs, ["docs/pay.md:+1"]);
    }

    #[test]
    fn removed_lines_are_placed_at_the_base_and_whole_files_need_a_whole_file_selector() {
        let n = registry();
        let empty = Names::new();
        let removed = Changed { path: "tests/pay.rs".into(), added: false, n: 1 };
        // the base has it in change.test; the head's registry is gone, but removals read the base
        let mut head = n.clone();
        head.remove(TEST);
        assert_eq!(prove(&claim("test", "pay"), TEST, &n, &head, &[removed.clone()]), Proof::Holds { lines: 1 });
        assert_eq!(
            prove(&claim("test", "pay"), TEST, &empty, &empty, &[removed]),
            Proof::Undeclared { domain: TEST.into() }
        );
        // a binary or rename-only change of a file the domain takes whole is inside; of another, not
        assert_eq!(prove(&claim("test", "pay"), TEST, &n, &n, &[add("tests/pay.rs", 0)]), Proof::Holds { lines: 1 });
        let Proof::Outside(o) = prove(&claim("docs", "pay"), DOCS, &n, &n, &[add("src/pay.rs", 0)]) else { panic!() };
        assert_eq!(o, vec![Outside { of: DOCS.into(), count: 1, runs: vec!["src/pay.rs".into()] }]);
    }

    #[test]
    fn a_subject_the_registry_does_not_name_is_a_path() {
        let n = registry();
        assert_eq!(prove(&claim("docs", "docs/pay.md:2"), DOCS, &n, &n, &[add("docs/pay.md", 2)]), Proof::Holds { lines: 1 });
        assert_eq!(prove(&claim("docs", "pay"), DOCS, &n, &n, &[]), Proof::Empty);
        assert_eq!(domain_of("refactor"), None);
    }

    #[test]
    fn records_and_selectors_are_the_claim_not_the_change() {
        let diff = "diff --git a/.qual b/.qual\n--- a/.qual\n+++ b/.qual\n@@ -0,0 +1 @@\n+{}\n\
                    diff --git a/docs/pay.md b/docs/pay.md\n--- a/docs/pay.md\n+++ b/docs/pay.md\n@@ -2 +2 @@\n-It pays.\n+It pays now.\n";
        let got = changed(&crate::diff::parse(diff));
        assert_eq!(
            got,
            [
                Changed { path: "docs/pay.md".into(), added: false, n: 2 },
                Changed { path: "docs/pay.md".into(), added: true, n: 2 },
            ]
        );
    }
}
