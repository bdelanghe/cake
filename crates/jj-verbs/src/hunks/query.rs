//! The hunk query language.
//!
//! ```text
//! query     := or
//! or        := minus ('|' minus)*
//! minus     := and ('~' and)*              (binary ~: left minus right; looser than &, as in jj revsets)
//! and       := unary ('&' unary)*
//! unary     := '~' unary | primary         (unary ~: everything except)
//! primary   := '(' query ')' | name '(' args ')'
//! name      := changed | added | removed | renamed | mode_changed | binary_changed
//!            | all | none | id | lines
//! args      := term (',' term)*            (all()/none() take none; id()/lines() take one string)
//! term      := key ':' value
//! key       := path | file | before_path | after_path | from | to | content
//! value     := "string" | 'string' | bare       (a path value is a jj FILESET expression)
//! content   := content:[substring:|exact:|glob:|regex:]"text"     (substring by default)
//! ```
//!
//! Semantics (UNVERIFIED against the author's intent: jj-hunk 0.3.0 has no query language, so the
//! meaning of each predicate below is mine, stated here so it can be corrected):
//! * a query selects HUNKS, plus FILE-LEVEL changes (a rename, a mode change, a binary change) that
//!   have no hunks to select;
//! * `changed(..)`: hunks whose added or removed text matches `content`; with no `content`, every
//!   hunk of the files whose paths match; `added(..)` / `removed(..)`: the same, looking only at the
//!   added / removed text (and only hunks that add / remove anything);
//! * `renamed(from:, to:, path:)`, `mode_changed(..)`, `binary_changed(..)`: the file-level change,
//!   not its hunks;
//! * `path:` / `file:` match the before OR the after path; `before_path:` / `after_path:` one side;
//!   `from:` / `to:` are `before_path:` / `after_path:` for `renamed`;
//! * several terms in one predicate are ANDed; a predicate with no terms matches everything of its
//!   kind;
//! * `id("hunk-..")` is jj-hunk's id (change + place); `lines("hunk-..")` is the rebase-stable id
//!   over path + changed lines.

use std::collections::BTreeSet;

use anyhow::{Result, anyhow, bail};
use jj_lib::matchers::Matcher;
use jj_lib::str_util::{StringMatcher, StringPattern};

use super::diff::{Hunk, normalize_hunk_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pred {
    Changed,
    Added,
    Removed,
    Renamed,
    ModeChanged,
    BinaryChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// before OR after path matches the fileset
    Path(String),
    Before(String),
    After(String),
    /// `kind:text`, kind one of substring, exact, glob, regex
    Content(String, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    All,
    None,
    Id(String),
    Lines(String),
    Pred(Pred, Vec<Term>),
    Not(Box<Query>),
    And(Box<Query>, Box<Query>),
    Or(Box<Query>, Box<Query>),
    /// left minus right
    Minus(Box<Query>, Box<Query>),
}

/// What changed in one file between two trees.
#[derive(Debug, Clone)]
pub struct FileChange {
    pub before_path: Option<String>,
    pub after_path: Option<String>,
    pub mode_changed: bool,
    pub binary_changed: bool,
    pub hunks: Vec<Hunk>,
}

impl FileChange {
    /// The path the file has now (or had, when deleted).
    pub fn path(&self) -> &str {
        self.after_path
            .as_deref()
            .or(self.before_path.as_deref())
            .unwrap_or("")
    }
    fn renamed(&self) -> bool {
        matches!((&self.before_path, &self.after_path), (Some(a), Some(b)) if a != b)
    }
}

/// What a query picked in one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picked {
    /// the file-level change (rename, mode, binary) is selected
    pub file: bool,
    /// indices of the selected hunks
    pub hunks: BTreeSet<usize>,
}

impl Picked {
    pub fn is_empty(&self) -> bool {
        !self.file && self.hunks.is_empty()
    }
}

/// Resolves a fileset expression to a matcher; `Jj::matcher` is the repo-aware one (with the
/// plan's aliases), [`PlainFilesets`] needs no repo.
pub trait Filesets {
    fn matcher(&self, text: &str) -> Result<Box<dyn Matcher>>;
}

// ---------------------------------------------------------------------------------------------
// parsing

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Str(String),
    Bare(String),
    LParen,
    RParen,
    Comma,
    Colon,
    Pipe,
    Amp,
    Tilde,
}

fn lex(src: &str) -> Result<Vec<Tok>> {
    let cs: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < cs.len() {
        let c = cs[i];
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            ':' => {
                out.push(Tok::Colon);
                i += 1;
            }
            '|' => {
                out.push(Tok::Pipe);
                i += 1;
            }
            '&' => {
                out.push(Tok::Amp);
                i += 1;
            }
            '~' => {
                out.push(Tok::Tilde);
                i += 1;
            }
            '"' | '\'' => {
                let q = c;
                let mut s = String::new();
                i += 1;
                loop {
                    let Some(&d) = cs.get(i) else {
                        bail!("unterminated string starting with {q}");
                    };
                    i += 1;
                    if d == q {
                        break;
                    }
                    if d == '\\' && q == '"' {
                        let Some(&e) = cs.get(i) else {
                            bail!("dangling backslash")
                        };
                        i += 1;
                        s.push(match e {
                            'n' => '\n',
                            't' => '\t',
                            other => other,
                        });
                    } else {
                        s.push(d);
                    }
                }
                out.push(Tok::Str(s));
            }
            c if c.is_alphanumeric() || "_./*-+@#=!?[]{}^$".contains(c) => {
                let start = i;
                while i < cs.len()
                    && (cs[i].is_alphanumeric() || "_./*-+@#=!?[]{}^$".contains(cs[i]))
                {
                    i += 1;
                }
                let w: String = cs[start..i].iter().collect();
                // a word followed by '(' is a name, otherwise a bare value or a key
                if cs.get(i) == Some(&'(') {
                    out.push(Tok::Ident(w));
                } else {
                    out.push(Tok::Bare(w));
                }
            }
            other => bail!("unexpected {other:?} in the hunk query"),
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == Some(t) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: Tok) -> Result<()> {
        if self.eat(&t) {
            Ok(())
        } else {
            bail!("expected {t:?}, found {:?}", self.peek())
        }
    }

    // precedence, loosest first (jj revsets): `|`, binary `~`, `&`, unary `~`
    fn or(&mut self) -> Result<Query> {
        let mut l = self.minus()?;
        while self.eat(&Tok::Pipe) {
            l = Query::Or(Box::new(l), Box::new(self.minus()?));
        }
        Ok(l)
    }
    fn minus(&mut self) -> Result<Query> {
        let mut l = self.and()?;
        // after an operand a '~' is binary; at the start of an operand it is unary (see `unary`)
        while self.eat(&Tok::Tilde) {
            l = Query::Minus(Box::new(l), Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<Query> {
        let mut l = self.unary()?;
        while self.eat(&Tok::Amp) {
            l = Query::And(Box::new(l), Box::new(self.unary()?));
        }
        Ok(l)
    }
    fn unary(&mut self) -> Result<Query> {
        if self.eat(&Tok::Tilde) {
            return Ok(Query::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<Query> {
        match self.next() {
            Some(Tok::LParen) => {
                let q = self.or()?;
                self.expect(Tok::RParen)?;
                Ok(q)
            }
            Some(Tok::Ident(name)) => {
                self.expect(Tok::LParen)?;
                let q = self.call(&name)?;
                self.expect(Tok::RParen)?;
                Ok(q)
            }
            other => bail!("expected a predicate or '(', found {other:?}"),
        }
    }

    fn call(&mut self, name: &str) -> Result<Query> {
        match name {
            "all" => Ok(Query::All),
            "none" => Ok(Query::None),
            "id" | "lines" => {
                let Some(Tok::Str(s) | Tok::Bare(s)) = self.next() else {
                    bail!("{name}(..) takes one hunk id string");
                };
                let id =
                    normalize_hunk_id(&s).ok_or_else(|| anyhow!("{name}({s:?}): not a hunk id"))?;
                Ok(if name == "id" {
                    Query::Id(id)
                } else {
                    Query::Lines(id)
                })
            }
            "changed" | "added" | "removed" | "renamed" | "mode_changed" | "binary_changed" => {
                let pred = match name {
                    "changed" => Pred::Changed,
                    "added" => Pred::Added,
                    "removed" => Pred::Removed,
                    "renamed" => Pred::Renamed,
                    "mode_changed" => Pred::ModeChanged,
                    _ => Pred::BinaryChanged,
                };
                let mut terms = Vec::new();
                if self.peek() != Some(&Tok::RParen) {
                    loop {
                        terms.push(self.term(pred)?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                }
                Ok(Query::Pred(pred, terms))
            }
            other => bail!("unknown hunk predicate {other}()"),
        }
    }

    fn string(&mut self) -> Result<String> {
        match self.next() {
            Some(Tok::Str(s) | Tok::Bare(s)) => Ok(s),
            other => bail!("expected a value, found {other:?}"),
        }
    }

    fn term(&mut self, pred: Pred) -> Result<Term> {
        let Some(Tok::Bare(key)) = self.next() else {
            bail!("a term is key:value (path, file, before_path, after_path, from, to, content)");
        };
        self.expect(Tok::Colon)?;
        match key.as_str() {
            "path" | "file" => Ok(Term::Path(self.string()?)),
            "before_path" => Ok(Term::Before(self.string()?)),
            "after_path" => Ok(Term::After(self.string()?)),
            "from" | "to" => {
                if pred != Pred::Renamed {
                    bail!("{key}: is only for renamed(..)");
                }
                let v = self.string()?;
                Ok(if key == "from" {
                    Term::Before(v)
                } else {
                    Term::After(v)
                })
            }
            "content" => {
                // content:[kind:]"text"
                let first = self.string()?;
                if matches!(first.as_str(), "substring" | "exact" | "glob" | "regex")
                    && self.peek() == Some(&Tok::Colon)
                {
                    self.at += 1;
                    let text = self.string()?;
                    return Ok(Term::Content(first, text));
                }
                Ok(Term::Content("substring".into(), first))
            }
            other => bail!(
                "unknown term {other}: (path, file, before_path, after_path, from, to, content)"
            ),
        }
    }
}

impl Query {
    pub fn parse(src: &str) -> Result<Query> {
        let mut p = Parser {
            toks: lex(src)?,
            at: 0,
        };
        let q = p.or()?;
        if p.at < p.toks.len() {
            bail!("unexpected {:?} after the query", p.toks[p.at]);
        }
        Ok(q)
    }

    /// Pick from one file.
    pub fn eval(&self, f: &FileChange, fs: &dyn Filesets) -> Result<Picked> {
        let universe = || Picked {
            file: true,
            hunks: (0..f.hunks.len()).collect(),
        };
        Ok(match self {
            Query::All => universe(),
            Query::None => Picked::default(),
            Query::Id(id) => Picked {
                file: false,
                hunks: f
                    .hunks
                    .iter()
                    .filter(|h| &h.id == id)
                    .map(|h| h.index)
                    .collect(),
            },
            Query::Lines(id) => Picked {
                file: false,
                hunks: f
                    .hunks
                    .iter()
                    .filter(|h| &h.lines_id(f.path()) == id)
                    .map(|h| h.index)
                    .collect(),
            },
            Query::Pred(p, terms) => eval_pred(*p, terms, f, fs)?,
            Query::Not(q) => {
                let inner = q.eval(f, fs)?;
                let all = universe();
                Picked {
                    file: all.file && !inner.file,
                    hunks: all.hunks.difference(&inner.hunks).copied().collect(),
                }
            }
            Query::And(a, b) => {
                let (a, b) = (a.eval(f, fs)?, b.eval(f, fs)?);
                Picked {
                    file: a.file && b.file,
                    hunks: a.hunks.intersection(&b.hunks).copied().collect(),
                }
            }
            Query::Or(a, b) => {
                let (a, b) = (a.eval(f, fs)?, b.eval(f, fs)?);
                Picked {
                    file: a.file || b.file,
                    hunks: a.hunks.union(&b.hunks).copied().collect(),
                }
            }
            Query::Minus(a, b) => {
                let (a, b) = (a.eval(f, fs)?, b.eval(f, fs)?);
                Picked {
                    file: a.file && !b.file,
                    hunks: a.hunks.difference(&b.hunks).copied().collect(),
                }
            }
        })
    }
}

fn path_matches(m: &dyn Matcher, path: &Option<String>) -> bool {
    path.as_deref()
        .and_then(|p| jj_lib::repo_path::RepoPathBuf::from_relative_path(p).ok())
        .is_some_and(|rp| m.matches(&rp))
}

fn content_matcher(kind: &str, text: &str) -> Result<StringMatcher> {
    Ok(StringPattern::from_str_kind(text, kind)
        .map_err(|e| anyhow!("content:{kind}:{text:?}: {e}"))?
        .to_matcher())
}

fn eval_pred(pred: Pred, terms: &[Term], f: &FileChange, fs: &dyn Filesets) -> Result<Picked> {
    // path terms narrow the files; content terms narrow the hunks
    let mut files_ok = true;
    let mut content: Vec<StringMatcher> = Vec::new();
    for t in terms {
        match t {
            Term::Path(p) => {
                let m = fs.matcher(p)?;
                files_ok &= path_matches(&*m, &f.before_path) || path_matches(&*m, &f.after_path);
            }
            Term::Before(p) => files_ok &= path_matches(&*fs.matcher(p)?, &f.before_path),
            Term::After(p) => files_ok &= path_matches(&*fs.matcher(p)?, &f.after_path),
            Term::Content(kind, text) => content.push(content_matcher(kind, text)?),
        }
    }
    if !files_ok {
        return Ok(Picked::default());
    }
    let text_ok = |s: &str| content.iter().all(|m| m.is_match(s));
    Ok(match pred {
        Pred::Renamed => Picked {
            file: f.renamed(),
            hunks: BTreeSet::new(),
        },
        Pred::ModeChanged => Picked {
            file: f.mode_changed,
            hunks: BTreeSet::new(),
        },
        Pred::BinaryChanged => Picked {
            file: f.binary_changed,
            hunks: BTreeSet::new(),
        },
        Pred::Changed | Pred::Added | Pred::Removed => {
            let hunks: BTreeSet<usize> = f
                .hunks
                .iter()
                .filter(|h| match pred {
                    Pred::Added => !h.added.is_empty() && text_ok(&h.added),
                    Pred::Removed => !h.removed.is_empty() && text_ok(&h.removed),
                    _ => content.is_empty() || text_ok(&h.added) || text_ok(&h.removed),
                })
                .map(|h| h.index)
                .collect();
            // `changed(path:..)` with no content term also names a change that has no hunks at all
            // (a rename, a mode change, a binary change)
            let file = pred == Pred::Changed
                && content.is_empty()
                && f.hunks.is_empty()
                && (f.renamed() || f.mode_changed || f.binary_changed);
            Picked { file, hunks }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hunks::diff::hunks_of;

    struct Plain;
    impl Filesets for Plain {
        fn matcher(&self, text: &str) -> Result<Box<dyn Matcher>> {
            crate::hunks::plain_matcher(text)
        }
    }

    fn file(path: &str, before: &str, after: &str) -> FileChange {
        FileChange {
            before_path: Some(path.into()),
            after_path: Some(path.into()),
            mode_changed: false,
            binary_changed: false,
            hunks: hunks_of(before, after),
        }
    }

    fn pick(q: &str, f: &FileChange) -> Picked {
        Query::parse(q).unwrap().eval(f, &Plain).unwrap()
    }

    const BEFORE: &str = "a\nb\nc\nd\ne\nf\ng\nh\n";
    const AFTER: &str = "a\nB\nc\nd\ne\nf\nNEW codex\ng\n";

    #[test]
    fn parses_every_predicate_operator_and_argument_form() {
        for q in [
            "all()",
            "none()",
            "changed()",
            r#"added(content:"codex")"#,
            r#"removed(content:regex:"^b$")"#,
            r#"added(content:exact:"x\n", path:'src ~ glob:"**/*_test.rs"')"#,
            "renamed(from:old.rs, to:new.rs)",
            "mode_changed(path:src)",
            "binary_changed()",
            r#"id("hunk-aaaa")"#,
            r#"lines("hunk-bbbb")"#,
            r#"(added(content:"a") | removed(content:"b")) & ~changed(path:docs) ~ none()"#,
            r#"added(content:glob:"*codex*", before_path:"a", after_path:"b")"#,
        ] {
            Query::parse(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        }
    }

    #[test]
    fn refuses_what_it_cannot_read_and_says_what() {
        for (q, why) in [
            ("", "expected a predicate"),
            ("changed(", "a term is key:value"),
            ("changed(nope:1)", "unknown term"),
            ("sponge()", "unknown hunk predicate"),
            ("changed() changed()", "after the query"),
            ("added(from:x)", "only for renamed"),
            (r#"id("zz")"#, "not a hunk id"),
            ("added(content:\"x)", "unterminated"),
            ("changed(path)", "expected Colon"),
            ("changed(x)", "expected Colon"),
        ] {
            let e = Query::parse(q).unwrap_err().to_string();
            assert!(e.contains(why), "{q:?}: {e}");
        }
    }

    #[test]
    fn precedence_is_unary_tilde_then_and_then_binary_tilde_then_or() {
        // a | b & c   ==  a | (b & c)
        let q = Query::parse("all() | none() & none()").unwrap();
        assert!(matches!(q, Query::Or(_, r) if matches!(*r, Query::And(..))));
        // a & b ~ c   ==  (a & b) ~ c
        let q = Query::parse("all() & none() ~ none()").unwrap();
        assert!(matches!(q, Query::Minus(l, _) if matches!(*l, Query::And(..))));
        // a ~ b & c   ==  a ~ (b & c)
        let q = Query::parse("all() ~ none() & none()").unwrap();
        assert!(matches!(q, Query::Minus(_, r) if matches!(*r, Query::And(..))));
        // a ~ b | c   ==  (a ~ b) | c
        let q = Query::parse("all() ~ none() | none()").unwrap();
        assert!(matches!(q, Query::Or(l, _) if matches!(*l, Query::Minus(..))));
        // ~a & b   ==  (~a) & b
        let q = Query::parse("~all() & none()").unwrap();
        assert!(matches!(q, Query::And(l, _) if matches!(*l, Query::Not(_))));
    }

    #[test]
    fn added_and_removed_look_at_their_own_side_of_the_hunk() {
        let f = file("src/lib.rs", BEFORE, AFTER);
        assert_eq!(f.hunks.len(), 3);
        let codex = pick(r#"added(content:"codex")"#, &f);
        assert_eq!(codex.hunks.len(), 1);
        let b = pick(r#"removed(content:exact:"b\n")"#, &f);
        assert_eq!(b.hunks.len(), 1);
        assert!(pick(r#"removed(content:"codex")"#, &f).hunks.is_empty());
        // changed looks at both sides
        assert_eq!(pick(r#"changed(content:"b")"#, &f).hunks.len(), 1);
        assert_eq!(pick("changed()", &f).hunks.len(), 3);
    }

    #[test]
    fn content_kinds_substring_exact_glob_regex() {
        let f = file("f", "x\nfoo bar\ny\n", "x\nfoo baz\ny\n");
        assert_eq!(pick(r#"added(content:"baz")"#, &f).hunks.len(), 1);
        assert_eq!(pick(r#"added(content:substring:"baz")"#, &f).hunks.len(), 1);
        assert!(pick(r#"added(content:exact:"baz")"#, &f).hunks.is_empty());
        assert_eq!(
            pick(r#"added(content:exact:"foo baz\n")"#, &f).hunks.len(),
            1
        );
        assert_eq!(pick(r#"added(content:glob:"foo*")"#, &f).hunks.len(), 1);
        assert_eq!(pick(r#"added(content:regex:"ba[z]")"#, &f).hunks.len(), 1);
        assert!(
            Query::parse(r#"added(content:regex:"(")"#)
                .unwrap()
                .eval(&f, &Plain)
                .is_err()
        );
    }

    #[test]
    fn path_args_are_jj_filesets() {
        let f = file("src/a_test.rs", "1\n", "2\n");
        assert_eq!(pick("changed(path:src)", &f).hunks.len(), 1);
        assert!(pick("changed(path:docs)", &f).hunks.is_empty());
        assert!(
            pick(r#"changed(path:'src ~ glob:"**/*_test.rs"')"#, &f)
                .hunks
                .is_empty()
        );
        assert_eq!(
            pick(r#"changed(path:'src ~ glob:"**/*_x.rs"')"#, &f)
                .hunks
                .len(),
            1
        );
        assert_eq!(pick(r#"changed(file:"src/a_test.rs")"#, &f).hunks.len(), 1);
        assert_eq!(pick("changed(after_path:src)", &f).hunks.len(), 1);
    }

    #[test]
    fn operators_combine_and_negate() {
        let f = file("f", BEFORE, AFTER);
        let both = pick(r#"added(content:"codex") | removed(content:"b")"#, &f);
        assert_eq!(both.hunks.len(), 2);
        let and = pick(r#"changed() & added(content:"codex")"#, &f);
        assert_eq!(and.hunks.len(), 1);
        let minus = pick(r#"changed() ~ added(content:"codex")"#, &f);
        assert_eq!(minus.hunks.len(), 2);
        let not = pick(r#"~added(content:"codex")"#, &f);
        assert_eq!(not.hunks.len(), 2);
        assert!(pick("none()", &f).is_empty());
        assert_eq!(pick("all()", &f).hunks.len(), 3);
    }

    #[test]
    fn id_and_lines_pick_one_hunk_and_lines_survives_a_move() {
        let f = file("f", BEFORE, AFTER);
        // the b -> B hunk sits at the top, so a new first line changes its context (the id), not its text
        let h = &f.hunks[0];
        let by_id = pick(&format!(r#"id("{}")"#, h.id), &f);
        assert_eq!(by_id.hunks.iter().copied().collect::<Vec<_>>(), [h.index]);
        let moved = file("f", &format!("top\n{BEFORE}"), &format!("top\n{AFTER}"));
        assert!(
            pick(&format!(r#"id("{}")"#, h.id), &moved).hunks.is_empty(),
            "id binds the place"
        );
        let by_lines = pick(&format!(r#"lines("{}")"#, h.lines_id("f")), &moved);
        assert_eq!(by_lines.hunks.len(), 1, "lines() survives the move");
    }

    #[test]
    fn file_level_predicates_select_the_file_not_its_hunks() {
        let mut f = file("new.rs", "x\n", "y\n");
        f.before_path = Some("old.rs".into());
        assert!(pick("renamed(from:old.rs, to:new.rs)", &f).file);
        assert!(pick("renamed(from:old.rs, to:new.rs)", &f).hunks.is_empty());
        assert!(!pick("renamed(from:other.rs)", &f).file);
        assert!(!pick("mode_changed()", &f).file);
        f.mode_changed = true;
        f.binary_changed = true;
        assert!(pick("mode_changed(path:new.rs)", &f).file);
        assert!(pick("binary_changed()", &f).file);
    }
}
