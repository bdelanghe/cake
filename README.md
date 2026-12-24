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
One `pr/` branch is allowed, and only for the pay lane: `push pr/pay-sandbox-fold6 --expect <sha> --commit <sha> --approval <id> --apply` asks to move that branch on the default box from the commit `--expect` names (forty zeroes: it does not exist yet) to the commit `--commit` names, under one cake-box-push/v1 sign. Without `--apply` it prints the push and, on stderr, the programs and files an `--apply` would use; it reads no sign. `--apply` without `--approval` is refused. With both, cake goes in this order, and any refusal before the spend leaves the sign unspent:
- git, ssh and chitin are fixed by absolute path before anything runs: each at one exact path, `~/.nix-profile/bin/<name>`, with the home from the password database, and refused when it is not there. There is no list and no fallback: on macOS `/usr/bin/git` is the Xcode shim, so no system directory stands in. So are the ssh config and known-hosts file (`~/.ssh/config`, `~/.ssh/known_hosts`), chitin's state directory (`~/.local/state/chitin`) and the void list (`~/.lobby/ops/cake-home/VOID_APPROVALS`). No environment variable moves any of them;
- the void list, read now, does not name the id;
- `chitin intent verify <id> --subject git:<commit> --json` is ok for that id, signed by bobby, and its `text_sha256` is the sha256 of the text in chitin's `approved/<id>.json`; that text ends in a strict cake-box-push/v1 block naming this box, this ref, this expect, this commit and this id, not expired by the clock read then; and this read-only verify carries chitin#273's `block`, the same block cake reads, and does not say it authorizes;
- the commit is a commit object in this repository, read by object id only, and a private repository with no refs of its own, borrowing this repository's objects, reads it the same;
- one `git ls-remote` shows the box holding `--expect` there (nothing, for zeroes). A box that already holds `--commit`, or holds anything else, is refused. This only saves the sign from a push that cannot go; it is not what the result is judged by;
- the clock, read again, is before the block's expiry; then the spend, `--consume cake-box-push`, exits 0 with `ok`, `authorizes: true`, `consumed.executor` cake-box-push, and the same id, signer, text digest and `block`. A second use is refused here. From here on any failure leaves the sign spent;
- the clock, read again, is before the expiry; then the void list, read again, last;
- one `git push --porcelain` from the private repository of `<commit>^{commit}` to `refs/heads/pr/pay-sandbox-fold6`, with `--expect` as the lease (for zeroes, a lease that the branch does not exist).

The result is what that push's own status line for the branch says, and nothing else. `*` (created), ` ` (fast-forward) and `+` (forced) mean this push moved it. `=` means the box already held the commit when the push arrived: another writer put it there, and cake says it did not move the branch. `!` (such as a lease that no longer holds), any other flag, no line, or a line for another ref is a failure, and cake does not claim the branch moved.

Every program runs with an empty environment plus a fixed allowlist: `PATH` (ssh's own directory, `/usr/bin`, `/bin`), a fixed `HOME`, and `LANG=C`. git also gets `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_TERMINAL_PROMPT=0` and a fixed `GIT_SSH_COMMAND` (the fixed ssh, `-F` the fixed config, the fixed known-hosts file, `StrictHostKeyChecking=yes`, `BatchMode=yes`, no control socket, no agent forwarding), with `-c` overrides for hooks, fsmonitor, credential helpers, askpass, push signing and protocols. Because the push runs in the private repository, this repository's own config (`url.*.insteadOf`, `include.path`, hooks, `remote.*`) is never read for it. chitin gets `CHITIN_STATE_DIR` explicitly.

What this does not cover: anything running as the same user can change the fixed files and programs themselves; a `ProxyJump` hop is checked against what the ssh config names for it; the box key must work without an agent; the box's own hooks are its own, and so is its git: the push's far side is the `git-receive-pack` the box's login finds; and a sign withdrawn (voided) after the last void-list read, in the moment before git starts, is not seen. The new commit need not descend from the old one, since the fold is rebased. There is no deletion. Any other `pr/` name, another box, `HEAD` or `--lease` for it is refused. No flag or variable changes the remote, the box, the ref, or the programs and files above.
Pass the full expected remote SHA as the lease. Forty zeroes require a new ref.
`run` starts a detached Planar session with a fresh job name.
`status` shows the recorded exit code and log tail. The job log records **did** with the exact commit used by that Activity.

All three Operations print their argument vector as JSON by default. Add `--apply` to execute it.
Cake uses the configured `planar-jump` SSH alias. The same version of `cake` must be on the box's PATH for run and status.
The box is `work-goal1-claxbot-pay` unless `--box <box>` comes first. `--box` names that box or a member of the Planar pool `seats` (`seats-xxxx`), and no other box.

```sh
cake box push absorb-wip --lease "$EXPECTED_SHA"
cake box run clax-check-1 -- clax-check
cake box status clax-check-1
cake box --box seats-vqw7 status clax-check-1
```

The `clax-check` recipe snapshots the box's `absorb-wip` once when the job starts and runs the
deploy-script tests, `cargo check --locked`, and the Clax server admin payments test in that order.
The job writes `~/out/<name>.log` and publishes `~/out/<name>.rc` when it finishes. Use a fresh job
name for a retry. The exit code can be absent while a job is running or if Planar interrupted it.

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
