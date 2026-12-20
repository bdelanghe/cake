<h1 align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/wordmark-dark.svg"><img src="assets/wordmark.svg" alt="cake: a slice of rainbow layer cake with sprinkles beside the word cake" width="360"></picture></h1>

<p align="center"><img src="assets/tagline.png" alt="one commit. many PRs. nothing lost." width="420"></p>

## ONE COMMIT GOES IN. A TOWER COMES OUT. 👑

Smash everything into one feral wip commit. cake cuts it into slices, **one PR per slice**, and stacks the ones that need each other. Then it **PROVES not one crumb is missing**. Slices plus fridge rebuild your commit's tree, exactly. Otherwise: no icing, no serving, no exceptions, princess.

You never babysit the tower. Edit the commit, run it again, and a slice branch moves only if its slice, or one below it, changed.

<p align="center"><img src="assets/mascot.png" alt="the cake mascot, a smiling slice of rainbow layer cake with its arms up" width="180"></p>

## BEHOLD THE STACK

Say your commit has `core`, an `api` that needs `core`, a `ui` that needs `api`, and some `docs` minding their own business (an example, not output). The tower goes `main`, then `core`, then `api`, then `ui` on top. `docs` gets its own little plate:

```
           ui      PR into api
          api      PR into core
         core      PR into main        docs   PR into main
    ─────────────── main ───────────────────────────────────
```

- **Tall when it must be.** `cake plan` starts every slice on the trunk and chains one onto another only where `cake deps` finds it needs it (Rust only).
- **A real GitHub Stack.** `cake serve pr` makes one native Stack per chain of two or more. Stacks merge bottom-up, so unrelated slices stay separate PRs.
- **The same cake every time.** Same wip, same plan, same commits. [A test says so](crates/cake-core/tests/bake.rs).

## Lick the spoon (sends nothing to GitHub) 🍰

`cargo build -p cake` makes `target/debug/cake`; put it on your PATH. Then, in a git repo, on the branch with your one commit (base `main`, wip `HEAD`; change with `--base` and `--wip`):

```sh
mkdir -p cake/slice
cake plan > cake/slice/cut.toml    # one slice per top-level directory
cake show                          # every slice, every hunk, iced or not
cake ice                           # prove it; writes cake.lock
cake bake                          # preview the slice branches
cake serve pr --github-repo you/repo --dry-run   # preview the PRs
```

Wrecked the cut? `cake ice --check` fails and names the crumbs, like this (an example):

```
unassigned: README.md#959754e5cada
Error: not iced: 1 problem(s) (see `cake crumbs`)
```

## The verbs, all screaming

<p><img src="assets/verb-show.png" alt="cake show: the cake mascot reading a map of a branching diagram" width="100"><br>
<b><code>cake show</code></b>: GAZE at the whole cake.</p>

<p><img src="assets/verb-move.png" alt="cake move: the cake mascot pushing a purple block marked with a right arrow" width="100"><br>
<b><code>cake move &lt;path#id&gt; &lt;owner|fridge&gt;</code></b>: yeet a hunk into another slice. If that would un-ice the cake, the plan stays put.</p>

<p><img src="assets/verb-ice.png" alt="cake ice: the cake mascot in sunglasses among ice crystals, with a green check mark" width="100"><br>
<b><code>cake ice</code></b>: the proof. Every hunk in exactly one place, or you get NOTHING. <code>--check</code> is the read-only CI gate.</p>

<p><img src="assets/verb-fridge.png" alt="cake fridge: the cake mascot resting beside an open fridge holding two slices" width="100"><br>
<b><code>cake fridge</code></b>: hunks you hold back on purpose, with the plan's reason. Chilled, never lost.</p>

<p><img src="assets/verb-bake.png" alt="cake bake: the cake mascot in a chef's hat holding a spatula beside an oven baking three slices" width="100"><br>
<b><code>cake bake --apply</code></b>: one commit per slice, on local branches. Pushes nothing, never rewrites your commit.</p>

<p><img src="assets/verb-serve-pr.png" alt="cake serve pr: the cake mascot in headphones at a laptop beside three pull requests, two with green checks and one with a heart" width="100"><br>
<b><code>cake serve pr --github gh</code></b>: TOWER TIME. Push the slice branches first. Titles and bodies are rendered from intent records; a slice with none is never sent.</p>

- **`cake plate <slice>`**: done fussing. The next serve marks its PR ready, and `cake ice --check` fails if its tree or PR body moves. `cake unplate` lets it wiggle.
- **`cake land`**: land the plated, ready, green slices from the bottom, one squash per PR. A dry run until `--apply`. Read [docs/landing.md](docs/landing.md) first.

## Run Clax checks on the cake-box

The cake-box answers **can**. Cake provides the CLI Interface with three Operations.
`push` sends the current worktree's `HEAD` to `absorb-wip` or `scratch/<name>` in the box's bare repository.
Pass the full expected remote SHA as the lease. Forty zeroes require a new ref.
`run` starts a detached Planar session with a fresh job name.
`status` shows the recorded exit code and log tail. The job log records **did** with the exact commit used by that Activity.

All three Operations print their argument vector as JSON by default. Add `--apply` to execute it.
Cake uses the configured `planar-jump` SSH alias. The same version of `cake` must be on the box's PATH for run and status.
The box is `work-goal1-claxbot-pay` unless `--box <box>` comes first. `--box` names that box or a member of the Planar pool `seats-small` (`seats-small-xxxx`), and no other box.

```sh
cake box push absorb-wip --lease "$EXPECTED_SHA"
cake box run clax-check-1 -- clax-check
cake box status clax-check-1
cake box --box seats-small-vqw7 status clax-check-1
```

The `clax-check` recipe snapshots the box's `absorb-wip` once when the job starts and runs the
deploy-script tests, `cargo check --locked`, and the Clax server admin payments test in that order.
The job writes `~/out/<name>.log` and publishes `~/out/<name>.rc` when it finishes. Use a fresh job
name for a retry. The exit code can be absent while a job is running or if Planar interrupted it.

### Test a repository's Bazel workspace on a box

The `bazel-test` recipe answers **can** for one repository at one scratch branch. It adds two Operations and one recipe.
`push scratch/<name> --repo <repo>` sends the current worktree's `HEAD` to that branch of `~/<repo>.git` on the box.
It is a plain push: a new branch or a fast-forward, with no force and no lease. The box needs no GitHub credential.
The bare repository must already be on the box. Cake does not make it.
`run <job> -- bazel-test <repo> scratch/<name> remote|local` snapshots that branch once and runs `bazel test //...` in the snapshot.
`remote` names the workspace's own `--config=remote`, so actions run on the Buildbarn workers the box is attached to.
`local` names no remote and keeps a disk cache on the box, in `~/.cache/cake-box`.
A workspace that needs more to build on a box defines a config named `box` in its own `.bazelrc`. The recipe names it when it is there.
`log <job>` shows the exit code and a longer end of the log than `status`. The log holds the output of each failing test.
Exit 0 is a pass. `status` and `log` say whose any other exit code is.
`the command's own` is Bazel's, after it ran to its end: 3 means a test failed.
`cake's own` is exit 1 when cake failed before Bazel could run (no `bazel` on the PATH, an unknown branch, a failed extract); the log's last line says why.

```sh
cake box --box seats-small-vqw7 push scratch/run-1 --repo cake
cake box --box seats-small-vqw7 run test-1 -- bazel-test cake scratch/run-1 local
cake box --box seats-small-vqw7 status test-1
cake box --box seats-small-vqw7 log test-1
```

The job log records **did**: the repository, the branch and the exact commit that Activity tested.

## Boring but true

- git and GitHub only; the dependency check and `bake`'s workspace handling read Rust and Cargo only. Shallow clones are untested.
- cake's slice commits are unsigned ([docs/signing.md](docs/signing.md)).
- If you write in layers and the stack is your source of truth, this is not your cake.

## With Claude Ship

[Claude Ship](https://code.claude.com/docs/en/claude-ship) (Anthropic's Code Review, PR Steward and Claude Approvals, and the `/ship` command) starts where cake stops. It works on a pull request that already exists; its pages on `/ship`, PR Steward and Claude Approvals describe no way to split a change or build a stack. cake makes the PRs and Ship can review them. This section is from Ship's docs as read on 2026-11-23 and from cake's code; nobody has run cake on a repository with Ship turned on.

- **A fix goes into the wip, never into a slice.** PR Steward, and `/steward` on a slice's PR, push commits to the PR's branch, and a slice branch is build output. A commit pushed there is not in your commit. `cake serve pr` then refuses (`push the slice branches first: nothing was sent`, because GitHub's tree is no longer the baked one), and the next `cake watch` pass that serves replaces the branch: it reads its lease from origin just before each push (`crates/cake/src/watch.rs`).
- **Keep PR Steward on Manual** in a repository cake serves, and your own PR Steward setting off "Act on its own". Set to On, it starts when a PR is marked ready for review, which is what serving a pinned slice does. On one PR, `@claude stop` or removing the `claude-pr-steward-watching` label stops it.
- **`/ship` on the wip branch is the opposite cut**: it pushes that branch and opens one PR for all of it. For a review of the wip before you cut it, `/code-review` is the review alone.
- **Claude Approvals is not cake's approval.** The first is a GitHub check decided by `.claude/approvals.yml`; the second is a signed message that `cake land` asks for. Read docs/landing.md, "Claude Ship", before you land where Ship is on.

Every verb and plan key: [docs/reference.md](docs/reference.md). Also [naming](docs/naming.md), [qualifier](docs/qualifier.md), [selectors](docs/selectors.md) and [the sticker sheet](assets/README.md).

## License

MIT. See [LICENSE](LICENSE). Copyright (c) 2026 Robert DeLanghe.

<p align="center"><img src="assets/mark.svg" alt="cake: a slice of rainbow layer cake with white icing and sprinkles" width="64"><br>GO EAT. 🎉</p>

### Absorb files and tidy branches

`cake batter absorb --repo PATH --recipe absorb.toml` prints the planned tree and each source's result. Paths are exact, repository-relative files. Sources that name the same path must agree on its contents and mode.

```toml
batter = "refs/heads/wip/example"
expected_base = "<full commit ID>"
skip = [{ ref = "refs/heads/old-plan", reason = "superseded by the current cut" }]

[[sources]]
ref = "refs/heads/test-runner"
paths = ["scripts/run-tests.sh"]
```

`--apply` advances the local batter by one unsigned commit if the expected base still holds. Use a batter branch that is clear of worktrees. `--push-to PATH` also advances the same ref in a separate bare repository on the same lease.

`cake tidy branches --repo PATH --owner LOGIN --bundle BACKUP` reports branches whose tips are ancestors of main or the owner's batter, or are recorded in the verified bundle. Local ownership uses the tip's committer email and the configured Git committer email. Use `--owner-email EMAIL` when those identities differ. Add `--github-repo OWNER/REPO` to protect open PR heads and bases from the clone's origin, or supply those branch names one per line with `--open-pr-heads FILE`. One of those sources is required for `--apply`, which deletes eligible local refs only. Checked-out branches are always kept. With GitHub, supply an owner branch inventory using `--remote-branches FILE` (branch name in the first column) to print remote deletion intents with their exact tips for signing.
