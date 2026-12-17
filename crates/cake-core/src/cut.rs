//! The cut file: the plan (`--plan`, default `cake/slice/pr.toml`).

use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Cut {
    #[serde(default)]
    pub meta: Meta,
    #[serde(default, rename = "slice")]
    pub slices: Vec<Slice>,
    /// The fridge: hunks held back, with a reason (`[fridge]`; the old `[box]` and `[hold]` are accepted).
    #[serde(alias = "box", alias = "hold", rename = "fridge")]
    pub fridge: Hold,
    /// Frozen registry matches keyed by quality, including qualities without a slice.
    #[serde(default)]
    pub matches: std::collections::BTreeMap<String, Vec<crate::names::Match>>,
    /// The selection of each named selector the slices `selects`, by name: not in the plan's
    /// text, but resolved over the diff by [`crate::selector::attached`] before `resolve` reads it.
    #[serde(skip)]
    pub selections: std::collections::BTreeMap<String, crate::selector::Selection>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct Meta {
    pub base: Option<String>,
    pub gate: Option<String>,
    /// The slice check (`cake fix`): a shell command run in each slice's own extracted tree, in
    /// stack order, cached by the slice's tree. `{crates}` becomes `-p <name>` for every crate the
    /// slice's derived workspace has (see `crate::cargo::derive`); empty when it has none. A slice
    /// may override this with its own `check` (below).
    pub check: Option<String>,
    /// Tools the check command needs that only a later slice's own hunk provides (a CI workflow
    /// install step, a vendored binary): `name = "<hunk selector or slice id>"`. A slice whose
    /// chain does not hold that hunk runs the check with `name` hidden from `PATH`, so a test that
    /// fails closed without the tool fails the same way `cake fix` would see it fail under CI.
    #[serde(default)]
    pub check_provides: std::collections::BTreeMap<String, String>,
    /// Paths an external tool reads from a slice's own pushed tree (gitleaks' `.gitleaks.toml`):
    /// when a slice's chain lacks one of these and its check fails, `cake fix` proposes moving the
    /// path's hunk back into the earliest slice that needs it, instead of only looking forward.
    #[serde(default)]
    pub check_reads: Vec<String>,
    /// How long before a slice is stale: `7d` (the default), overridable per slice.
    pub stale_after: Option<String>,
    /// What a slice's branch is called, as an explicit override: this prefix, then the slice id. A
    /// plan drafted from PR records says `""` (the ids are already the branch names pr/cut.sh
    /// makes). Absent = each slice's branch is its qual's tag ([`qual_branch`]); a plan none of
    /// whose slices carries a qual keeps the old `cake/` ([`Cut::branch_of`]).
    pub head_prefix: Option<String>,
    /// The branch a PR on the base goes into, when `base` is not a branch name (a commit, or
    /// `origin/main`). Absent = `base`.
    pub trunk: Option<String>,
    /// How a slice's branch is named when the slice has no `head` of its own: `{n}` its place in
    /// the plan (1..), `{id}` its id, `{slug}` the first three words of its `outcome` (else its id).
    /// Absent = `head_prefix` + id. E.g. `stack/{n}-{slug}`.
    pub branch: Option<String>,
    /// The most words a slice's `outcome` may have (default 6); `ice` fails a longer one.
    pub title_words: Option<usize>,
    /// The GitHub repository the slices are cut for (`owner/name`). `cake plan` writes it from
    /// `--github-repo`, else from origin's URL on github.com. Absent = unknown: no repository's
    /// rule applies. On an Empathic one ([`is_empathic`]) the Nix class is never served
    /// ([`Cut::never`]).
    pub repo: Option<String>,
    /// The sha256 of the names registry a derived plan was resolved against
    /// ([`crate::names::registry_sha256`]): an input of the cut, so the plan's hash covers it.
    pub names_sha256: Option<String>,
}

/// What no slice of an Empathic plan may serve, whatever its own `[fridge] never` says: any `*.nix`
/// file, any `flake.lock`, and everything under a top-level `nix/`. Selectors, matched as a
/// plan's own `never` is.
pub const EMPATHIC_NIX: &[&str] = &["**.nix", "flake.lock", "**/flake.lock", "nix/**"];

/// Why a slice of an Empathic plan may not serve the [`EMPATHIC_NIX`] class.
pub const EMPATHIC_NIX_WHY: &str = "Nix stays in the fridge on Empathic repositories";

/// Whether `repo` (`owner/name`, as `[meta] repo` names it) is an Empathic repository: the owner
/// `empathic`, without regard to case, as GitHub compares owners. A URL naming an `empathic` owner
/// counts too, as `cake stand --all` reads origin's.
/// The branch a qual's tag names, literally: every `:` becomes `/` and nothing else changes, no
/// prefix added (`quality:buy-credits` -> `quality/buy-credits`, `a:b:c` -> `a/b/c`,
/// `buy-credits` -> `buy-credits`). One-to-one and reversible (`/` back to `:`), so a tag that
/// already holds a `/` is refused, as is one whose branch `git check-ref-format --branch` would
/// reject ([`branch_name_ok`]): it is refused, never rewritten.
pub fn qual_branch(tag: &str) -> anyhow::Result<String> {
    if tag.contains('/') {
        anyhow::bail!("qual {tag:?} holds a '/': its branch would not map back to one tag");
    }
    let b = tag.replace(':', "/");
    if !branch_name_ok(&b) {
        anyhow::bail!("qual {tag:?} gives branch {b:?}, which git check-ref-format refuses");
    }
    Ok(b)
}

/// Whether `git check-ref-format --branch` accepts `b` (git-check-ref-format(1), rules 1-10).
pub fn branch_name_ok(b: &str) -> bool {
    !b.is_empty()
        && b != "@"
        && !b.starts_with('-')
        && !b.starts_with('/')
        && !b.ends_with('/')
        && !b.ends_with('.')
        && !b.contains("//")
        && !b.contains("..")
        && !b.contains("@{")
        && !b.chars().any(|c| c.is_ascii_control() || " ~^:?*[\\".contains(c))
        && b.split('/').all(|c| !c.starts_with('.') && !c.ends_with(".lock"))
}

impl Cut {
    /// The branch of a slice with no `head` of its own when the plan has no `branch` template
    /// (cake_gh::head_of applies those two first): the plan's `head_prefix` + its id, an explicit
    /// override; else its qual's tag ([`qual_branch`]). A plan none of whose slices carries a qual
    /// (written before quals) keeps `cake/<id>`. Refused, naming the slice: one with no qual in a
    /// plan whose slices carry quals, and a qual git would not take as a branch.
    pub fn branch_of(&self, slice_id: &str) -> anyhow::Result<String> {
        if let Some(p) = &self.meta.head_prefix {
            return Ok(format!("{p}{slice_id}"));
        }
        let s = self.slices.iter().find(|s| s.id == slice_id);
        match s.and_then(|s| s.qual.as_deref()) {
            Some(q) => qual_branch(q).map_err(|e| anyhow::anyhow!("slice {slice_id}: {e}")),
            None if self.slices.iter().all(|s| s.qual.is_none()) => Ok(format!("cake/{slice_id}")),
            None => anyhow::bail!("slice {slice_id} has no qual, so it has no branch name (give it a qual, a `head`, or the plan a `head_prefix` or `branch`)"),
        }
    }
}

pub fn is_empathic(repo: &str) -> bool {
    let r = repo.trim().to_ascii_lowercase();
    r.starts_with("empathic/") || r.contains("/empathic/") || r.contains(":empathic/")
}

/// Whether `path` is in the [`EMPATHIC_NIX`] class.
pub fn is_empathic_nix(path: &str) -> bool {
    EMPATHIC_NIX
        .iter()
        .any(|s| *s == path || crate::resolve::glob(s, path))
}

#[derive(Debug, Deserialize, Clone)]
pub struct Slice {
    pub id: String,
    /// Read only to refuse it ([`Cut::static_values`]): a PR's title is its intent record's.
    #[serde(default)]
    pub title: String,
    /// The earlier slice this one stacks on; absent = the previous slice (or the base).
    pub base: Option<String>,
    pub body: Option<String>,
    /// Read for old plans but ignored: every PR is opened ready for review, never draft.
    pub draft: Option<bool>,
    /// The PR's state lives here; GitHub is its projection. Absent = cake leaves that field alone;
    /// present (even empty) = GitHub is made to hold exactly this list.
    pub assignees: Option<Vec<String>>,
    /// Requested reviewers (logins).
    pub reviewers: Option<Vec<String>>,
    pub labels: Option<Vec<String>>,
    /// The claims this slice proves, one per line ("claim → test"). Plan data only: a PR body states qualities, never proof.
    #[serde(default)]
    pub proves: Vec<String>,
    /// The slice's prose (markdown): the body of the commit `cake bake` makes for it, and so the
    /// prose of its PR. Seeded once from a record's `## Why` and `## What changes`, then owned here.
    pub prose: Option<String>,
    /// What the PR does, in plain words (at most `[meta] title_words`): the PR title is then
    /// `<n>/<m> <outcome>`, and the conventional commit subject moves into the body.
    pub outcome: Option<String>,
    /// The branch this slice's PR is on, when it must not follow `[meta] branch`: an open PR keeps
    /// its head (GitHub closes a PR whose head branch is renamed; measured, docs/naming.md).
    pub head: Option<String>,
    /// The qual this slice serves, as its intent's tag (`quality:buy-credits`): the first in plan
    /// order when several are grouped. Names the slice's branch ([`Cut::branch_of`]).
    pub qual: Option<String>,
    #[serde(default)]
    pub take: Vec<String>,
    /// Named selectors (`cake/selectors/<name>.toml`): the slice holds the changed lines inside
    /// what they find, ranked as a line selector in `take` is. Beside `take`, or instead of it.
    #[serde(default)]
    pub selects: Vec<String>,
    /// A slice that is a whole commit of the wip's history: its tree is that commit's tree. A plan
    /// whose slices are commits is one chain in commit order (each on the one before), and needs
    /// no `take`: ordered commits that edit the same lines again cannot be cut from the final
    /// diff by hunk, but each commit's tree is already the slice.
    pub commit: Option<String>,
    /// This slice's own threshold (`3d`, `2w`); absent = the plan's.
    pub stale_after: Option<String>,
    /// This slice's own check command; absent = `[meta] check`. `""` means the slice has none even
    /// when the plan does.
    pub check: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Hold {
    pub take: Vec<String>,
    pub why: Option<String>,
    /// When the fridge was filled on purpose (`YYYY-MM-DD`). The clock of what is in it does not
    /// run; after 90 days `show --fridge` asks "still want this?".
    pub since: Option<String>,
    /// What no slice may ever serve (PR records, patches, local annotations): selectors like
    /// `take` (also `path~text`, a hunk of `path` whose changed lines contain `text`). What they
    /// match is the fridge's; a slice that claims it is a problem, so `ice` (and `ice --check`)
    /// fails.
    #[serde(default)]
    pub never: Vec<String>,
}

/// What a plan holder does instead of a static PR value: the migration every refusal names.
pub const DERIVED_HOW: &str = "a PR's title, body and branch are derived from the slice's intent and claim records: move the text into an intent record (`qualifier record intent <file> \"<summary>\" --detail \"<why>\" --tag slice:<id>`) and drop the key from the plan (docs/derived-prs.md)";

impl Cut {
    /// The plan as written, whatever it carries: for cake's own rewrites of a plan (`move`,
    /// `toss`, `chain_by_deps`) and for tests. A plan a verb acts on is read with [`Cut::load`].
    pub fn parse(text: &str) -> anyhow::Result<Cut> {
        let cut: Cut = toml::from_str(text)?;
        // every slice must have a branch name: refuse here, naming the slice, rather than invent one
        if cut.meta.branch.is_none() {
            for s in cut.slices.iter().filter(|s| s.head.is_none()) {
                cut.branch_of(&s.id)?;
            }
        }
        Ok(cut)
    }

    /// The plan a verb acts on: [`Cut::parse`], refused when it carries a static PR value
    /// ([`Cut::static_values`]). Every PR field is derived (Bobby, 2026-12-15: "force the pr to
    /// be fully derived by cake. no static values in a toml").
    pub fn load(text: &str) -> anyhow::Result<Cut> {
        let cut = Cut::parse(text)?;
        cut.refuse_static()?;
        Ok(cut)
    }

    /// Every static PR value the plan carries, as `<slice>: <key>`: a slice's `title`, `body`,
    /// `prose`, `outcome` or `draft`, each a field of its PR typed by hand instead of derived from
    /// its records. (The branch, `head` and `[meta] branch`'s `{n}`, is derived next.)
    pub fn static_values(&self) -> Vec<String> {
        let mut out = vec![];
        for s in &self.slices {
            let keys = [
                ("title", !s.title.is_empty()),
                ("body", s.body.is_some()),
                ("prose", s.prose.is_some()),
                ("outcome", s.outcome.is_some()),
                ("draft", s.draft.is_some()),
            ];
            for (k, _) in keys.iter().filter(|(_, there)| *there) {
                out.push(format!("{}: {k}", s.id));
            }
        }
        out
    }

    /// An error naming every static PR value ([`Cut::static_values`]) and what to do instead.
    pub fn refuse_static(&self) -> anyhow::Result<()> {
        let found = self.static_values();
        if found.is_empty() {
            return Ok(());
        }
        anyhow::bail!(
            "the plan carries static PR values ({}); {DERIVED_HOW}",
            found.join(", ")
        )
    }

    /// The branch a PR on the base goes into: `[meta] trunk`, else `[meta] base`, else `main`. The
    /// one answer for every verb (serve, land, watch, resolve), so they agree on the trunk.
    pub fn trunk(&self) -> &str {
        self.meta
            .trunk
            .as_deref()
            .or(self.meta.base.as_deref())
            .unwrap_or("main")
    }

    /// Whether `b`, a slice's `base`, names the trunk rather than an earlier slice: the trunk
    /// branch, the plan's base (`origin/main` for trunk `main`), or `main`.
    pub fn is_trunk(&self, b: &str) -> bool {
        b == self.trunk() || Some(b) == self.meta.base.as_deref() || b == "main"
    }

    /// Whether the slices are whole commits ([`Slice::commit`]).
    pub fn by_commit(&self) -> bool {
        self.slices.iter().any(|s| s.commit.is_some())
    }

    /// Each slice's parent: the earlier slice it stacks on, or `None` when it stands on the base
    /// (its own PR on the trunk). A `base` naming an earlier slice is that slice; any other `base`
    /// (the trunk) is none; no `base` is the slice before (none for the first).
    pub fn parents(&self) -> Vec<Option<usize>> {
        self.slices
            .iter()
            .enumerate()
            .map(|(i, s)| match s.base.as_deref() {
                Some(b) => self.slices[..i].iter().position(|x| x.id == b),
                None => i.checked_sub(1),
            })
            .collect()
    }

    /// The slices slice `i` stands on, itself included, bottom first.
    pub fn chain_of(&self, i: usize) -> Vec<usize> {
        let ps = self.parents();
        let mut out = vec![i];
        let mut at = i;
        while let Some(p) = ps[at] {
            out.push(p);
            at = p;
        }
        out.reverse();
        out
    }

    /// Slice `id`'s own check command: its `check` when given (even `""`, meaning none), else
    /// `[meta] check`.
    pub fn check_of(&self, id: &str) -> Option<&str> {
        let s = self.slices.iter().find(|s| s.id == id)?;
        match s.check.as_deref() {
            Some("") => None,
            Some(c) => Some(c),
            None => self.meta.check.as_deref(),
        }
    }

    /// Whether the plan is for an Empathic repository: its `[meta] repo` says so ([`is_empathic`]).
    pub fn empathic(&self) -> bool {
        self.meta.repo.as_deref().is_some_and(is_empathic)
    }

    /// Why this plan may not be served to `target` (`owner/name`, the `--github-repo` of `serve
    /// pr`), or `None` when it may. An Empathic target needs a plan that says it is Empathic
    /// (`[meta] repo`): the rule that keeps Nix in the fridge is read from the plan alone, so a plan
    /// without `repo`, or naming another repository, would serve Nix there. Refused rather than
    /// filled in from the target, so what is served is always the plan on disk, as `ice --check`
    /// and an approval's hash read it.
    pub fn refuses_target(&self, target: &str) -> Option<String> {
        if !is_empathic(target) || self.empathic() {
            return None;
        }
        let has = match self.meta.repo.as_deref() {
            None => "no [meta] repo".to_string(),
            Some(r) => format!("[meta] repo = {r:?}"),
        };
        Some(format!(
            "{target} is an Empathic repository and the plan has {has}, so Nix would not stay in the fridge: add [meta] repo = {target:?} to the plan and ice it again; nothing was sent"
        ))
    }

    /// What no slice may serve, each selector with why when it is not the plan's own: `[fridge]
    /// never`, then, on an Empathic plan, [`EMPATHIC_NIX`]. The one list resolve reads (so `ice`,
    /// `ice --check`, `show`, `bake`, `serve` and `fix`'s re-ice) and ice by commit reads, so they
    /// agree on what is the fridge's. The drafters (`cake plan`, `cake new --from-pop`, `plan
    /// --from-pr-records`) have no plan yet: they leave the same [`EMPATHIC_NIX`] class out of
    /// their slices.
    pub fn never(&self) -> Vec<(&str, Option<&'static str>)> {
        let nix: &[&str] = if self.empathic() { EMPATHIC_NIX } else { &[] };
        self.fridge
            .never
            .iter()
            .map(|n| (n.as_str(), None))
            .chain(nix.iter().map(|n| (*n, Some(EMPATHIC_NIX_WHY))))
            .collect()
    }

    /// Whether owner `user`'s tree holds owner `has`'s hunks: `has` is `user` or a slice `user`
    /// stands on. The fridge holds everything; nothing but the fridge holds the fridge.
    pub fn sees(&self, user: &str, has: &str) -> bool {
        if user == has || user == "fridge" {
            return true;
        }
        let Some(i) = self.slices.iter().position(|s| s.id == user) else {
            return false;
        };
        self.chain_of(i).iter().any(|&j| self.slices[j].id == has)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_empathic_nix_class_is_nix_files_flake_locks_and_the_top_level_nix_folder() {
        for p in ["flake.nix", "a/b/default.nix", "flake.lock", "nix/x.toml"] {
            assert!(is_empathic_nix(p), "{p} is Nix");
        }
        for p in ["nixpkgs.md", "src/nix.rs", "docs/flake-notes.md"] {
            assert!(!is_empathic_nix(p), "{p} is not Nix");
        }
    }

    #[test]
    fn only_an_empathic_plan_adds_the_nix_class_to_never() {
        let plan = |repo: &str| {
            Cut::parse(&format!(
                "[meta]\n{repo}\n[fridge]\ntake = []\nnever = [\".qual\"]\n"
            ))
            .unwrap()
        };
        let sels = |c: &Cut| -> Vec<String> {
            c.never().iter().map(|(n, _)| n.to_string()).collect()
        };
        let e = plan("repo = \"Empathic/clax\"");
        assert!(e.empathic());
        assert_eq!(sels(&e)[0], ".qual");
        assert!(sels(&e).iter().any(|n| n == "**.nix"), "{:?}", sels(&e));
        assert!(e.never().iter().skip(1).all(|(_, w)| *w == Some(EMPATHIC_NIX_WHY)));
        for other in ["repo = \"bdelanghe/cake\"", ""] {
            let c = plan(other);
            assert!(!c.empathic());
            assert_eq!(sels(&c), [".qual"]);
        }
    }

    #[test]
    fn an_empathic_target_refuses_a_plan_that_does_not_say_it_is_empathic() {
        let plan =
            |meta: &str| Cut::parse(&format!("[meta]\n{meta}\n[fridge]\ntake = []\n")).unwrap();
        for meta in ["", "repo = \"bdelanghe/clax\""] {
            let why = plan(meta).refuses_target("empathic/clax").expect(meta);
            assert!(why.contains("[meta] repo = \"empathic/clax\""), "{why}");
            assert!(why.contains("nothing was sent"), "{why}");
            assert!(plan(meta).refuses_target("Empathic/clax").is_some(), "{meta}");
        }
        // an Empathic plan may go to any repository; any plan may go to one that is not Empathic
        assert_eq!(plan("repo = \"empathic/clax\"").refuses_target("empathic/clax"), None);
        assert_eq!(plan("").refuses_target("bdelanghe/clax"), None);
        assert_eq!(plan("repo = \"bdelanghe/x\"").refuses_target("bdelanghe/clax"), None);
    }

    #[test]
    fn a_plan_with_static_pr_values_is_refused_at_load_naming_each_slice_and_key() {
        let text = "[[slice]]\nid='a'\ntitle='feat: a'\ndraft=true\ntake=['a']\n[[slice]]\nid='b'\nprose='why'\noutcome='B'\ntake=['b']\n[[slice]]\nid='c'\ntake=['c']\n[fridge]\ntake=[]\n";
        let cut = Cut::parse(text).unwrap();
        assert_eq!(
            cut.static_values(),
            ["a: title", "a: draft", "b: prose", "b: outcome"]
        );
        let err = Cut::load(text).unwrap_err().to_string();
        assert!(
            err.contains("static PR values (a: title, a: draft, b: prose, b: outcome)"),
            "{err}"
        );
        assert!(err.contains("intent record"), "{err}");
        assert!(Cut::load("[[slice]]\nid='c'\ntake=['c']\n[fridge]\ntake=[]\n").is_ok());
    }
}
