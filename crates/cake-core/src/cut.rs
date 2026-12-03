//! The cut file (`pr/cut.toml`).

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
    /// What a slice's branch is called: this prefix, then the slice id. Absent = `cake/`; a plan
    /// drafted from PR records says `""` (the ids are already the branch names pr/cut.sh makes).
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
    /// A public site to link in the PR bodies of one repo. Absent = no link.
    pub site: Option<Site>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Site {
    /// The only repo (`owner/name`) whose PR bodies have the link.
    pub repo: String,
    pub url: String,
    /// What the link says.
    pub text: String,
    /// Declared, never looked up: the link is in no body until this is true.
    #[serde(default)]
    pub live: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Slice {
    pub id: String,
    pub title: String,
    /// The earlier slice this one stacks on; absent = the previous slice (or the base).
    pub base: Option<String>,
    pub body: Option<String>,
    /// Open the PR as a draft (absent = ready for review).
    pub draft: Option<bool>,
    /// The PR's state lives here; GitHub is its projection. Absent = cake leaves that field alone;
    /// present (even empty) = GitHub is made to hold exactly this list.
    pub assignees: Option<Vec<String>>,
    /// Requested reviewers (logins).
    pub reviewers: Option<Vec<String>>,
    pub labels: Option<Vec<String>>,
    /// The claims this slice proves, one per line ("claim → test"); the body's `## Proves`.
    #[serde(default)]
    pub proves: Vec<String>,
    /// The slice's prose (markdown): the body of the commit `cake bake` makes for it, and so the
    /// prose of its PR. Seeded once from a record's `## Why` and `## What changes`, then owned here.
    pub prose: Option<String>,
    /// What the PR does, in plain words (at most `[meta] title_words`): it is then the PR title
    /// (no counter: GitHub's stack numbers the PRs), and the conventional commit subject moves into the body.
    pub outcome: Option<String>,
    /// The branch this slice's PR is on, when it must not follow `[meta] branch`: an open PR keeps
    /// its head (GitHub closes a PR whose head branch is renamed; measured, docs/naming.md).
    pub head: Option<String>,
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

impl Cut {
    pub fn parse(text: &str) -> anyhow::Result<Cut> {
        let cut: Cut = toml::from_str(text)?;
        // cake's own site is linked from cake's own PRs and nobody else's, whatever the plan declares
        if let Some(s) = &cut.meta.site {
            let rest = s.url.split_once("://").map_or(s.url.as_str(), |(_, r)| r);
            let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or(rest);
            let host = host.rsplit('@').next().unwrap_or(host);
            let host = host.split(':').next().unwrap_or(host);
            let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
            let cakes = host == "cake.place" || host.ends_with(".cake.place");
            if cakes && !s.repo.eq_ignore_ascii_case("bdelanghe/cake") {
                anyhow::bail!(
                    "[meta.site] links {} from {}: only bdelanghe/cake links it",
                    s.url,
                    s.repo
                );
            }
        }
        Ok(cut)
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
