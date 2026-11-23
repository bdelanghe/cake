<h1 align="center"><img src="assets/wordmark.png" alt="cake: a slice of rainbow layer cake with sprinkles beside the word cake" width="360"></h1>

**I work in one commit, always, and the stack is generated.**

cake is a function of two trees and a plan: the base tree, your working commit's tree, and a plan that divides the difference between them into slices (one PR each). History on either side is irrelevant to the cut and its proof (only the optional prose fallback below reads commits). cake **proves the split lost nothing**: the slices plus what you held back rebuild your commit's tree exactly, and CI enforces it with a lock file.

The stack is build output. You do not maintain it: change the commit or the plan and re-run, and only the slices that changed move.

- **It cannot lose or duplicate code.** `cake ice` refuses a cut where any hunk is unclaimed or claimed twice, or where the slices applied in order do not give your commit's tree. `cake ice --check` is the same test, read-only, for CI.
- **Your commit is never rewritten**, and **cake never holds a GitHub token** (GitHub is reached only through the `gh` CLI, which reads its own token).
- **Everything below sends nothing to GitHub.**

## Try it (nothing leaves your machine)

Build once (`cargo build -p cake`; the binary is `target/debug/cake`), then in a git repo, on the branch holding your one commit (default base `main`, default wip `HEAD`; `--base` and `--wip` change them):

```sh
mkdir -p cake/slice
cake plan > cake/slice/pr.toml     # draft the plan: one slice per top-level directory
cake show                          # every slice with its hunks, and whether it is iced
cake move <path#id> fridge         # hold one hunk back (take <path#id> from `cake show`)
cake ice                           # prove the cut lossless; writes cake.lock
cake serve pr --github-repo you/repo --dry-run   # print the PRs it would open; sends nothing
```

Real output, from running those on a two-slice plan of cake's own README change (flags `--plan`, `--lock`, `--base origin/main` added because it ran inside cake's checkout; hunk ids are specific to that diff):

```
$ cake show
pr/crates (1 hunks)
  crates/cake-core/tests/readme.rs#bcba9470411d
pr/root (12 hunks)
  README.md#959754e5cada
  ... (11 more)
fridge (0 hunks)
iced

$ cake move crates/cake-core/tests/readme.rs#bcba9470411d fridge
moved crates/cake-core/tests/readme.rs#bcba9470411d to fridge; iced, cake.lock written

$ cake ice --check
iced: 3 steps (slices + fridge); tree identical to HEAD; .demo/cake.lock matches

$ cake serve pr --github-repo you/repo --dry-run
POST /repos/you/repo/pulls
  {"base":"origin/main", ... "head":"cake/pr/crates","title":"crates"}
POST /repos/you/repo/pulls
  {"base":"origin/main", ... "head":"cake/pr/root", ...}
plan sha256: 0b2635a0b96b4310fe4227957f0c7ed7f162ba7b378239196c6689a5c657cab9
```

Break the cut and the gate says where. Drop the `README.md` slice from the plan and run `cake ice --check`:

```
unassigned: README.md#959754e5cada
unassigned: README.md#4b5001415006
... (12 hunks in all)
Error: not iced: 12 problem(s) (see `cake crumbs`)
```

`cake crumbs` lists the same hunks. `cake bake` (add `--apply` to create the local slice branches) would make `cake/pr/crates` and `cake/pr/root`.

**Undo.** Nothing to undo in your work: cake never rewrites your commit, so `HEAD` is unchanged after `bake --apply` (checked), and `git branch -D cake/<slice> ...` removes the local slice branches it made (checked); on GitHub, close the PRs. Everything else is derived files (the plan, `cake.lock`). `cake undo` only puts back the last `cake toss` of a slice.

**Who writes a PR's title and prose?** Today, the plan *can*: a slice's `outcome` sets the title (`<n>/<m> <outcome>`) and its `prose` is the prose. When those are absent, cake still falls back to the messages of the commits in `base..wip` that touch only that slice's files (it also read the wip commit's subject for a title in the run above). So the plan is not yet the only owner; making it so is a code change, tracked separately (see docs/reference.md, "Where a PR's title and body come from").

## The four words

- **wip**: the one commit (the tip of the branch you cut; `--wip`, default `HEAD`).
- **plan**: a TOML file, default `cake/slice/pr.toml`, that says which files or hunks each slice owns.
- **cake.lock**: the proof `cake ice` writes: each slice's tree, and that they rebuild the wip. CI fails if it no longer matches.
- **fridge**: hunks you hold back on purpose, with a reason. Slices plus fridge rebuild the wip, so held-back code is accounted for, never silently dropped. A cut is **iced** when that holds.

## Proof

cake checks its own history this way. CI (`.github/workflows/check.yml`) runs, over cake's history after the prototype cut by crate (frozen wip `1e05949`):

```
$ cake ice --check --plan cake/self/pr.toml --lock cake/self/cake.lock --wip 1e05949
iced: 6 steps (slices + fridge); tree identical to 1e05949; cake/self/cake.lock matches
```

## Why generate the stack

Each claim here is in the code today.

- **Re-runnable.** `cake bake` derives one commit per slice from the wip and the plan, with the wip's author and dates and no signature, so the same inputs give the same commits, and a slice branch moves only when its slice or one below it changed (`crates/cake-core/tests/bake.rs`, `baking_again_is_the_same_commits_and_a_branch_moves_only_when_its_slice_or_one_below_changed`). `cake serve pr --update` then patches only what differs on GitHub.
- **More than `git diff wip top`.** That only shows the stack equals the wip if you ship everything. `ice` proves it with the held-back part named: the fridge is exactly the difference, and `[fridge] never` lists what no slice may serve (`ice` fails if one does).
- **A plan can be written by an agent and still be trusted.** `ice` checks nothing is dropped or duplicated; `cake deps` checks no slice uses a name only a later slice defines (`ice` refuses a plan with such a dependency).
- **It feeds GitHub's native stacks.** `cake serve pr` opens one native Stack per chain through GitHub's stacks API (shapes checked against github/rest-api-description c66e298).

Use something else if you write in layers and the stack itself is your source of truth, if you are not on GitHub, or if you are not on Rust: the cut and `ice` work on git hunks (the run above cut Rust and Markdown), but the dependency check and `bake`'s workspace handling read Rust and Cargo only.

## With Claude Ship

[Claude Ship](https://code.claude.com/docs/en/claude-ship) (Anthropic's Code Review, PR Steward and Claude Approvals, and the `/ship` command) starts where cake stops. It works on a pull request that already exists; its pages on `/ship`, PR Steward and Claude Approvals describe no way to split a change or build a stack. cake makes the PRs and Ship can review them. This section is from Ship's docs as read on 2026-11-23 and from cake's code; nobody has run cake on a repository with Ship turned on.

- **A fix goes into the wip, never into a slice.** PR Steward, and `/steward` on a slice's PR, push commits to the PR's branch, and a slice branch is build output. A commit pushed there is not in your commit. `cake serve pr` then refuses (`push the slice branches first: nothing was sent`, because GitHub's tree is no longer the baked one), and the next `cake watch` pass that serves replaces the branch: it reads its lease from origin just before each push (`crates/cake/src/watch.rs`).
- **Keep PR Steward on Manual** in a repository cake serves, and your own PR Steward setting off "Act on its own". Set to On, it starts when a PR is marked ready for review, which is what serving a pinned slice does. On one PR, `@claude stop` or removing the `claude-pr-steward-watching` label stops it.
- **`/ship` on the wip branch is the opposite cut**: it pushes that branch and opens one PR for all of it. For a review of the wip before you cut it, `/code-review` is the review alone.
- **Claude Approvals is not cake's approval.** The first is a GitHub check decided by `.claude/approvals.yml`; the second is a signed message that `cake land` asks for. Read docs/landing.md, "Claude Ship", before you land where Ship is on.

## Limits

Shallow clones: not tested. cake compares trees, and the only history it reads is `base..wip` (for the fallback prose above), `merge-base --is-ancestor` checks (`sync`, restack) and a `merge-tree` replay between named commits, none of which walks past the base tip. So a depth-1 clone of `main` (a real tip commit, not a synthetic copy) with your one commit on top should work, but nobody has run it. A synthetic copy of main would give the baked branches a parent GitHub does not know.

git and GitHub only; jj is not required (cake's CLI runs `git`; `crates/jj-verbs` is an unused-by-the-CLI library). The dependency check is Rust/Cargo only. `cake plan` drafts one slice per top-level directory, each standing on the trunk, and chains a slice onto another only where it needs it.

## More

- [docs/reference.md](docs/reference.md): the pipeline in order, the plan file with every key, every verb with its status, how PR titles and bodies are derived, baking, serving, reading GitHub (`cake fetch`, `cake status`).
- [docs/landing.md](docs/landing.md): the part that merges and pushes (`cake land`, approvals and `--accept-failed`, `cake watch`). Review this before enabling any of it.
- [docs/naming.md](docs/naming.md), [docs/signing.md](docs/signing.md), [docs/qualifier.md](docs/qualifier.md).

## License

MIT. See [LICENSE](LICENSE). Copyright (c) 2026 Robert DeLanghe.
