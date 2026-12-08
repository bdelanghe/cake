<h1 align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/wordmark-dark.svg"><img src="assets/wordmark.svg" alt="cake: a slice of rainbow layer cake with sprinkles beside the word cake" width="360"></picture></h1>

<p align="center"><img src="assets/tagline.png" alt="one commit. many PRs. nothing lost." width="420"></p>

## Hear ye, hear ye! A royal decree from the bakery

**I work in one commit, always, and the stack is generated.** 👑

You bake ONE glorious, towering, overflowing wip commit. cake picks up the knife, cuts it into perfect little slices (one pull request each), stacks them on the cake stand in order, and then (this is the best part) **proves that not one crumb fell on the floor**. Every hunk lands in exactly one slice, or in the fridge on purpose. The slices plus the fridge rebuild your commit's tree exactly. If they do not, the cake is not iced, and nobody gets served. Those are the rules of the kingdom.

The stack is build output, like a cake is oven output. You never hand-stack the tiers. Change the commit or the plan, run it again, and only the slices that changed move. The rest stay perfectly frosted.

<p align="center"><img src="assets/mascot.png" alt="the cake mascot, a smiling slice of rainbow layer cake with its arms up" width="180"></p>

### The royal promises

- **Not a single crumb lost, not a single crumb doubled.** `cake ice` refuses a cut where any hunk is unclaimed or claimed twice, or where the slices applied in order do not give your commit's tree. `cake ice --check` is the same test, read-only, for CI.
- **Your commit is sacred and is never rewritten by the slicing verbs.** Only `cake stand --apply`, run by hand, rebases it onto a newer base, and it keeps a backup branch first.
- **cake acts as the GitHub account you declared, never as whoever the shell happens to be.** A targets file names the account per repository or per owner (`gh_user`); cake gets that account's token itself from a secret store, checks with GitHub that it is that account's, and hands it to the `gh` CLI for its own requests only. The `git fetch` and `git push` cake runs use the same token, for github.com alone and in git's environment only, so no ssh key or credential helper decides who pushes. A `GH_TOKEN` of another account in your shell is refused before anything is sent, and no token is ever printed (docs/reference.md, "The GitHub account").
- **The tasting below sends nothing to GitHub.** It all stays in your kitchen.

## The tasting menu (nothing leaves your kitchen) 🍰

Build once: `cargo build -p cake`, and the binary is `target/debug/cake`. Then, in a git repo, on the branch holding your one commit (default base `main`, default wip `HEAD`; `--base` and `--wip` change them):

```sh
mkdir -p cake/slice
cake plan > cake/slice/cut.toml    # sketch the cake: one slice per top-level directory
cake show                          # admire every slice with its hunks, and whether it is iced
cake move <path#id> fridge         # tuck one hunk in the fridge (take <path#id> from `cake show`)
cake ice                           # prove the cut lossless; writes cake.lock
cake serve pr --github-repo you/repo --dry-run   # print the PRs it would open; sends nothing
```

Real output, from running those on a two-slice plan of an earlier change to this very README (flags `--plan`, `--lock`, `--base origin/main` added because it ran inside cake's own checkout; hunk ids belong to that diff):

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

### Oh no, a crumb on the floor!

Drop the `README.md` slice from the plan and run `cake ice --check`. The gate gasps and points right at the crumbs:

```
unassigned: README.md#959754e5cada
unassigned: README.md#4b5001415006
... (12 hunks in all)
Error: not iced: 12 problem(s) (see `cake crumbs`)
```

`cake crumbs` lists the same hunks. `cake fridge` lists what you tucked away on purpose, with the plan's reason. `cake bake` shows the slice branches it would make (`cake/pr/crates` and `cake/pr/root` here), and `cake bake --apply` makes them locally. Nothing is pushed.

### Taking it all back

There is nothing to undo in your work. The slicing verbs never rewrite your commit, so `HEAD` is unchanged after `bake --apply` (checked), and `git branch -D cake/<slice> ...` sweeps away the local slice branches it made (checked). On GitHub, close the PRs. Everything else is derived files (the plan, `cake.lock`). `cake undo` only puts back the last `cake toss` of a slice.

## Meet the bakery crew

<p><img src="assets/verb-show.png" alt="cake show: the cake mascot reading a map of a branching diagram" width="120"><br>
<b><code>cake show</code></b>: the whole cake, every slice and its hunks, and whether it is iced.</p>

<p><img src="assets/verb-move.png" alt="cake move: the cake mascot pushing a purple block marked with a right arrow" width="120"><br>
<b><code>cake move &lt;path#id&gt; &lt;slice|fridge&gt;</code></b>: scoot one hunk to another slice or to the fridge. It re-ices, and leaves the plan alone if the move would not be iced.</p>

<p><img src="assets/verb-ice.png" alt="cake ice: the cake mascot in sunglasses among ice crystals, with a green check mark" width="120"><br>
<b><code>cake ice</code></b>: the proof. Slices plus fridge equal your commit, or no frosting. Writes <code>cake.lock</code>.</p>

<p><img src="assets/verb-fridge.png" alt="cake fridge: the cake mascot resting beside an open fridge holding two slices" width="120"><br>
<b><code>cake fridge</code></b>: the hunks held back on purpose, each with its reason. Kept, never dropped.</p>

<p><img src="assets/verb-bake.png" alt="cake bake: the cake mascot in a chef's hat holding a spatula beside an oven baking three slices" width="120"><br>
<b><code>cake bake</code></b>: one commit per slice, stacked in plan order, straight from the one wip commit. Same wip and plan, same commits, every time.</p>

<p><img src="assets/verb-serve-pr.png" alt="cake serve pr: the cake mascot in headphones at a laptop beside three pull requests, two with green checks and one with a heart" width="120"><br>
<b><code>cake serve pr</code></b>: one PR per slice, and one native GitHub Stack per chain. Try <code>--dry-run</code> first; it prints every request and the plan's sha256.</p>

## The four magic words ✨

- **wip**: the one commit (the tip of the branch you cut; `--wip`, default `HEAD`).
- **plan**: the cut, a TOML file, default `cake/slice/cut.toml` (`pr.toml`, its first name, is still read), that says which files or hunks each slice owns.
- **cake.lock**: the proof `cake ice` writes: each slice's tree, and that together they rebuild the wip. CI fails if it no longer matches.
- **fridge**: hunks you hold back on purpose, with a reason. Slices plus fridge rebuild the wip, so held-back code is accounted for, never silently dropped. A cut is **iced** when that holds.

## Why let the oven do the stacking

Every claim here is in the code today.

- **Bake it again and again.** `cake bake` derives one commit per slice with the wip's author and dates and no signature, so the same inputs give the same commits, and a slice branch moves only when its slice or one below it changed (`crates/cake-core/tests/bake.rs`, `baking_again_is_the_same_commits_and_a_branch_moves_only_when_its_slice_or_one_below_changed`). `cake serve pr --update` then patches only what differs on GitHub.
- **Fancier than `git diff wip top`.** That only shows the stack equals the wip if you ship everything. `ice` proves it with the held-back part named: the fridge is exactly the difference, and `[fridge] never` lists what no slice may serve (`ice` fails if one does).
- **An agent can write the plan and you can still trust the cake.** `ice` checks nothing is dropped or duplicated; `cake deps` checks no slice uses a name only a later slice defines (`ice` refuses a plan with such a dependency).
- **It feeds GitHub's native stacks.** `cake serve pr` opens one native Stack per chain through GitHub's stacks API (shapes checked against github/rest-api-description c66e298).

## The kingdom eats its own cake

cake checks its own history this way. CI (`.github/workflows/check.yml`) runs, over cake's history after the prototype was cut by crate (frozen wip `1e05949`):

```
$ cake ice --check --plan cake/self/pr.toml --lock cake/self/cake.lock --wip 1e05949
iced: 6 steps (slices + fridge); tree identical to 1e05949; cake/self/cake.lock matches
```

## Who writes the frosting on top?

That is, a PR's title and prose. Today the plan *can*: a slice's `outcome` sets the title (`<n>/<m> <outcome>`) and its `prose` is the prose. When those are absent, cake falls back to the messages of the commits in `base..wip` that touch only that slice's files. So the plan is not yet the only owner; making it so is a code change, tracked separately (see docs/reference.md, "Where a PR's title and body come from").

## Not every party needs this cake

Pick something else if you write in layers and the stack itself is your source of truth, if you are not on GitHub, or if you are not on Rust: the cut and `ice` work on any git hunks (the run above cut Rust and Markdown), but the dependency check and `bake`'s workspace handling read Rust and Cargo only.

## With Claude Ship

[Claude Ship](https://code.claude.com/docs/en/claude-ship) (Anthropic's Code Review, PR Steward and Claude Approvals, and the `/ship` command) starts where cake stops. It works on a pull request that already exists; its pages on `/ship`, PR Steward and Claude Approvals describe no way to split a change or build a stack. cake makes the PRs and Ship can review them. This section is from Ship's docs as read on 2026-11-23 and from cake's code; nobody has run cake on a repository with Ship turned on.

- **A fix goes into the wip, never into a slice.** PR Steward, and `/steward` on a slice's PR, push commits to the PR's branch, and a slice branch is build output. A commit pushed there is not in your commit. `cake serve pr` then refuses (`push the slice branches first: nothing was sent`, because GitHub's tree is no longer the baked one), and the next `cake watch` pass that serves replaces the branch: it reads its lease from origin just before each push (`crates/cake/src/watch.rs`).
- **Keep PR Steward on Manual** in a repository cake serves, and your own PR Steward setting off "Act on its own". Set to On, it starts when a PR is marked ready for review, which is what serving a pinned slice does. On one PR, `@claude stop` or removing the `claude-pr-steward-watching` label stops it.
- **`/ship` on the wip branch is the opposite cut**: it pushes that branch and opens one PR for all of it. For a review of the wip before you cut it, `/code-review` is the review alone.
- **Claude Approvals is not cake's approval.** The first is a GitHub check decided by `.claude/approvals.yml`; the second is a signed message that `cake land` asks for. Read docs/landing.md, "Claude Ship", before you land where Ship is on.

## The fine print on the cake box

- **Shallow clones: not tested.** cake compares trees, and the only history it reads is `base..wip` (for the fallback prose above), `merge-base --is-ancestor` checks (`sync`, restack) and a `merge-tree` replay between named commits, none of which walks past the base tip. So a depth-1 clone of `main` (a real tip commit, not a synthetic copy) with your one commit on top should work, but nobody has run it. A synthetic copy of main would give the baked branches a parent GitHub does not know.
- **git and GitHub only.** Most verbs run `git`. `cake list --query` reads hunks through jj-lib, linked into the binary (the `jj-verbs` crate, the only crate that links it), in a temporary workspace pointed at your existing git repo; you do not need the jj CLI.
- `cake plan` drafts one slice per top-level directory, each standing on the trunk, and chains a slice onto another only where it needs it.

## The recipe books 📚

- [docs/reference.md](docs/reference.md): the pipeline in order, the plan file with every key, every verb with its status, how PR titles and bodies are derived, baking, serving, reading GitHub (`cake fetch`, `cake status`), placing hunks dynamically (`cake fix`).
- [docs/landing.md](docs/landing.md): the part that merges and pushes (`cake land`, approvals and `--accept-failed`, `cake watch`). Read this before enabling any of it.
- [docs/naming.md](docs/naming.md), [docs/signing.md](docs/signing.md), [docs/qualifier.md](docs/qualifier.md).
- [docs/selectors.md](docs/selectors.md): the planned replacement for `take`. Named semantic selectors, each answering to a qualifier record, select what goes in a slice; a record comes first and its selector starts empty (design, not built). The spike: [docs/spikes/semantic-selectors.md](docs/spikes/semantic-selectors.md).
- [assets/README.md](assets/README.md): the sticker sheet, and the alt text every image here uses.

## License

MIT. See [LICENSE](LICENSE). Copyright (c) 2026 Robert DeLanghe.

<p align="center"><img src="assets/mark.svg" alt="cake: a slice of rainbow layer cake with white icing and sprinkles" width="64"><br>Long live the cake. 🎉</p>
