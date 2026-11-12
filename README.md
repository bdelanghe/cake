# cake

cake cuts one wip commit into an ordered set of **slices** (each becomes one pull request) plus a **fridge** (what is held back), proves the cut is lossless, and serves the slices as stacked GitHub PRs.

A cake is **iced** when every hunk of the wip is claimed exactly once (by a slice or the fridge) and the slices applied in order, plus the fridge, rebuild the wip's tree exactly. `cake ice` checks that and refuses to go on otherwise.

Invariants:
- The wip commit is never rewritten. Everything cake makes (slice branches, PRs) is derived from it.
- Baking is deterministic: the same wip and plan give the same commits.
- cake never reads, holds, prints or stores a GitHub token. Real GitHub is reached only through the GitHub CLI (`gh api`), which reads its own token at run time.

## The pipeline, in order

1. **Plan.** `cake plan` drafts the **plan** (a TOML file, default `cake/slice/pr.toml`; see below) from the wip: one slice per top-level directory, each standing on the trunk. A slice that needs another is chained onto it (`cake deps`). Edit it; `cake move <path#id> <slice|fridge>` sends one hunk elsewhere.
2. **Ice.** `cake ice` proves the cut lossless and writes `cake.lock`. `cake crumbs` says which hunks nobody claimed; `cake deps` what a slice needs from a later one. `cake ice --check` is the read-only CI gate.
3. **Bake.** `cake bake --apply` makes one local branch per slice from the wip (nothing is pushed).
4. **Push** the slice branches (you, or `cake watch`; `cake serve` never pushes).
5. **Serve.** `cake serve pr --github-repo o/r --dry-run`, then `--github gh`: one PR per slice, one native GitHub Stack per chain. Run again with `--update` after anything moves.
6. **Pin.** `cake pin <slice>` says a slice is done planning: its PR is marked ready and `ice --check` holds it still.
7. **Watch GitHub.** `cake fetch` and `cake status` read the PRs, checks and reviews.
8. **Land.** `cake land --github-repo o/r --github gh --apply` merges the ready run from the bottom.
9. **Sync.** After the author rebases the wip onto the trunk, `cake sync --apply` drops what landed. When every slice has landed, the cake is eaten.

`cake watch` runs sync, ice, unpin of moved slices, bake, push and serve in one pass for every wip branch that moved (see "Serving what moved").

## The plan file

One file holds the cut. Its default path is `cake/slice/pr.toml` (`--plan`); `cake watch` reads `<dir>/plan.toml`. (An older name for it was "cut file"; the code type is `Cut`.) A small one:

```toml
[meta]
base = "main"                   # what the slices are cut against
gate = "cargo test"             # `bake --gate` runs it in every slice's tree
stale_after = "14d"             # default 7d; a slice may set its own

[[slice]]                       # slices apply in order
id = "pr/core"                  # stable name (Cake-Slice trailer); never renamed
title = "feat(core): hunk ids"  # conventional subject
outcome = "Hunks get stable ids"  # PR title becomes "<n>/<m> <outcome>" (at most title_words words)
take = ["crates/core/**"]       # what this slice owns: path globs, or path#id for one hunk
proves = ["ids survive a rebase → tests/ids.rs"]
prose = "## Why\nIds must not move.\n"   # the baked commit's body, and the PR's prose

[[slice]]
id = "pr/cli"
title = "feat(cli): list verb"
base = "pr/core"                # stands on that slice; omitted = on the one before it
take = ["crates/cli/**"]
draft = true                    # PR state lives here: draft, assignees, reviewers, labels
reviewers = ["octocat"]

[fridge]
take = ["notes/**"]
why = "not for review"
never = [".qual/**"]            # no slice may ever serve these; ice fails if one does
```

Every key:

| table | key | meaning |
|---|---|---|
| `[meta]` | `base` | the ref slices are cut against (default `main`) |
| | `trunk` | the branch a PR on the base goes into, when `base` is a commit or `origin/main` |
| | `gate` | command `bake --gate` runs in every slice's tree |
| | `stale_after` | age after which a slice is stale (`7d` default; `45s`, `90m`, `36h`, `2w` also parse) |
| | `head_prefix` | branch name prefix (default `cake/`) |
| | `branch` | branch name template: `{n}` place, `{id}`, `{slug}` (first three words of `outcome`) |
| | `title_words` | most words in an `outcome` (default 6; `ice` fails a longer one) |
| `[[slice]]` | `id`, `title` | required |
| | `take` | what it owns: path globs, `path#id` for one hunk |
| | `base` | the earlier slice it stands on, or the trunk; absent = the previous slice |
| | `commit` | the slice is a whole commit of the wip's history (its tree is that commit's tree) |
| | `outcome`, `prose`, `proves` | PR title, baked commit body, the claims it proves |
| | `draft`, `assignees`, `reviewers`, `labels` | PR state; absent = cake leaves it alone |
| | `head` | pin the branch name of an already-open PR |
| | `body` | a body for the PR before derivation; `serve pr` replaces it with the derived one |
| | `stale_after` | this slice's own threshold |
| `[fridge]` | `take`, `why`, `since` | held-back hunks, the reason, the date they were put there |
| | `never` | selectors no slice may serve (`path~text` matches hunks of `path` whose changed lines contain `text`) |

(`[box]` and `[hold]` still parse as `[fridge]`.) The **owner** of a hunk is the slice, or the fridge, whose `take` claims it.

## Verbs

Every verb takes `--json` (one JSON value on stdout, the same data the text shows). Status: **built** (on main, tested), **partial**, **in review**, **not built**.

| verb | what it does | status |
|---|---|---|
| `plan` | draft a plan from the wip (see "Chains" below) | built |
| `plan --from-pr-records <dir> [--linear] [--never SEL]` | draft it from PR records: per-PR notes `NN-<slug>.md` with `## Paths`, `## Proves`, `## Why`, `## What changes` (HOLD.md = the fridge); `--linear` stacks each on the one before | built |
| `slice` | each slice's patch and tree into `--out` | built |
| `ice`, `ice --check` | prove the cut lossless, write `cake.lock`; `--check` is read-only and fails unless iced and `cake.lock` matches (with `--github-repo o/r --open pulls.json [--stacks stacks.json]` also if GitHub drifted from what cake derives) | built |
| `crumbs`, `fridge`, `list`, `show` | unclaimed hunks; the fridge and why; every hunk with its id; the whole cake | built |
| `move <path#id> <slice\|fridge>` | send one hunk elsewhere; re-ices, leaves the plan alone if the result is not iced (comments in the plan are not kept) | built |
| `deps` | what a slice needs from a later one, and the `move` that fixes it | built |
| `pin`, `unpin` | mark a slice done planning / planning again (`cake.pins`) | built |
| `bake [--apply] [--only SLICE]` | the slice branches from the wip (see "Baking") | built |
| `serve pr` | PRs and Stacks: `--dry-run`, `--github gh`, `--github http://127.0.0.1:PORT` (a local fakehub), `--update`, `--expect-plan SHA256`, `--only SLICE`, `--remote R`, `--bodies` | built |
| `serve ui` | | in review (PR #56; not on main at a70912a) |
| `fetch --github-repo o/r [--out F] [--stacks F]` | the plan's open PRs and stacks, exactly what `ice --check --open` and `serve pr --update --open` read | built |
| `status --github-repo o/r` | per slice: PR, state, draft, mergeable, checks (required or not), review decision | built |
| `land` | merge the ready run (see "Landing") | built |
| `sync [--onto REF] [--apply]` | drop what landed from the plan | built |
| `watch --targets T --state D [--land]` | one pass over every wip that moved | built |
| `signed-serve --targets T --state D` | serve one slice on a Bobby-signed chitin message `cake serve <repo> <slice> plan <sha256>` | built |
| `toss <slice\|fridge> [--apply]`, `undo` | throw a slice away on purpose (logged in `cake.oplog`); put the last toss back | built |
| `show --foryou`, `show --fridge` | the stale slices, oldest first, with land / fridge / toss; the fridge ("still want this?" after 90 days) | built |
| `new --from-pop <dir>` | draft a plan from a **pop**: a scratch worktree off a base ref (its **stand**) whose `.cake-pop.toml` names `stand` and `stick` (files the pop may not edit; one that did is refused). The key names are cake's own choice, not from a spec | partial |
| `serve pr --test`, `cake mcp`, `cake ui`, hunk selection through jj, `toss` at the jj level | | not built |

**jj or git?** cake's CLI selects hunks by running `git` (`crates/cake-core/src/tree.rs`). `crates/jj-verbs` is a separate library (the only crate that links jj-lib, pinned `=0.46.0`: hunk model and ids ported from jj-hunk, a query language, `Jj::file_changes/select/list/tree_with`) that no cake verb uses yet. There are no jj changes or bookmarks.

## Where a PR's title and body come from

One account (`derived_wants` in `crates/cake/src/main.rs`, over `cake_gh::wants`, which only holds the plan's defaults): `serve pr` **derives** both and ignores the plan's `body`.
- **Prose.** If the slice has `prose`, that is the prose (it is also the body of the commit `bake` makes). Otherwise: the commits in `base..wip` that change only the slice's files (outside the fridge; `wip:` and `HOLD` commits are private and never prose). A squashed wip has no per-slice commit, and the body says so.
- **Title.** The lead commit's subject, else the plan's `title`. With an `outcome` the title is `<n>/<m> <outcome>` and the subject moves to the first line of the body.
- **Body.** It opens with a glance, `> **n/m · outcome · phase**` and the first sentence of `## Why` (phase: planning = draft, pinned, ready), then the stack position and base, the files with their sizes, the `#[test]` functions the slice adds, and the slice's `proves`. See docs/naming.md.

## Chains

A **chain** is a run of slices each standing on the one before; a slice whose `base` is the trunk starts its own.
- `cake plan` drafts every slice on the trunk (its own chain of one), and chains a slice onto another only where `cake deps` finds that it needs it (`plan::draft`, `chain_by_deps`). One dependency per slice can be expressed; a slice that needs two keeps its base, and `ice` then refuses the plan and names the dependency. So a drafted plan is iced unless that happens.
- `serve pr` makes one native Stack per chain of two or more (`cake_gh::wants`, `plan_pr`). A Stack merges bottom-up only, which is why independent directories are separate PRs, not one stack.
- `land` treats every chain as its own queue and each pass lands from the first chain with a ready run (`land::plan_land_after`); `--apply` repeats until none is ready.
- `ice` applies slices cumulatively in order, so a slice based on the trunk is independent as a PR but not in the tree check.

## Landing (`cake land`)

`cake land --github-repo o/r --github gh [--apply]` is a bors-style queue. From the bottom of a chain it takes the longest run of slices whose PR is open, pinned, not a draft, and green (every check run of its head commit succeeded; the latest run of each name counts). The bottom PR must be on the trunk. It lands the run one PR at a time from the bottom, each with one `PUT …/pulls/{n}/merge-async` (`merge_method = squash`, `sha` = that PR's head as checked, so GitHub refuses if the head moved after the check). One at a time because GitHub bypasses rules only for the bottom-most PR of a stack. GitHub signs the squash (docs/signing.md). After a landing the PRs above are put back on the one below. Without `--apply` it is a dry run that says why each waiting slice waits.

### Approvals

Some landings need a signed word. An **approval** is a message on **chitin** (the signed message bus between Bobby's agents; `--approval <chitin msg id>`), sent by a signer whose key or passkey chitin verified.
- **Plan sha256** is the sha256 of the requests `serve pr` derives (what is sent to GitHub), not of the plan file (`cake serve pr --dry-run` prints it; `--expect-plan` makes serve refuse if it differs). An approval's text must name it. For approvals the hash is taken with no pins, since pinning changes only the glance, not what lands.
- **Approver classes** (`crates/cake/src/approvers.rs`, `policy/approvers.toml`): each changed file of the run falls in zero or more classes (own-pin, upstream-pin, authority-narrowing, secret-ref, bobby-only). A landing that touches one needs `--approval` naming the plan sha256, from a signer every touched class allows. Unclassified files land on green.
- **`--accept-failed ci-definition --approval <id> [--state D]`** is the most privileged act: land past exactly one failing check, `ci-definition`, a check a repository's CI is set to fail on any change to its `.github` (the name is `accept::ACCEPTABLE`; cake knows only the name). Required: the approval is from `bobby`, verified by key or passkey (a socket-tier "bobby" is any local process); it names the plan sha256; every slice is pinned and every other check green. The squash then merges with the rules bypassed (`bypass_rules`). The record is printed, appended to `<D>/land-audit.jsonl` (default `~/.local/state/cake`), commented on the PR and carried in the squash commit's message.
- **`--signatures-ruling <chitin msg id>`**: for repos the ruling names (bdelanghe/home, bdelanghe/cake), an all-green, pinned landing passes the required-signatures rules for cake's unsigned slice commits (Bobby's standing ruling); each audit line cites it.
- **`--merge-approval <chitin msg id>`**: on `empathic/*`, cake merges nothing unless Bobby's verified approval names `<repo>#<n>` and the head sha. Those repos' PRs are Bobby's, which is also why `watch` skips them (`watch.rs`).

## Baking (`cake bake`)

`cake bake [--apply]` makes the slice branches from the one wip commit: one commit per slice, stacked from the base in plan order, its tree the slice tree `ice` proves (so the top slice plus the fridge is the wip's tree), its message the slice's `title` and `prose` (`plan --from-pr-records` seeds the prose once from each record's `## Why` and `## What changes`). Author, committer and dates are the wip commit's and nothing is signed, so the same wip and plan give the same commits; a branch moves only when its slice or one below it changed. A dry run prints new / same / moves per branch; `--apply` points the local branches; nothing is pushed. A slice tree with a root Cargo `[workspace]` gets its own: `members` keeps the crates the slice has, `Cargo.lock` is the wip's pruned by `cargo metadata --offline` (no version moves), and the workspace must load (`cargo metadata --offline --locked`) or the slice is refused. `--gate` runs `[meta] gate` (or `--gate-cmd CMD`) in every slice's tree; every slice is checked and the ones that do not build are listed together. `cake bake` also refuses a tree that adds conflict markers outside Markdown.

## Serving (`cake serve pr`)

- `--dry-run` prints the GitHub requests and sends nothing. Only an iced cake is served.
- `--github gh` uses real GitHub through `gh api`. State is read per slice branch (`GET …/pulls?head=owner:branch`, then `GET …/stacks?pull_request=N`). Before sending anything, every slice's branch must be on GitHub (`GET …/branches/{b}`) at the same tree as the local baked branch, else nothing is sent (a commit GitHub rewrote with the same tree is reconciled; docs/signing.md). A GraphQL `errors` reply stops the run.
- `--github http://127.0.0.1:PORT` sends to a local **fakehub** (`cargo build -p cake-gh --features fake --bin fakehub`; binds loopback only, no token, no TLS). It implements the PR, Stack, check-run, review, branch-rule and merge-async routes, `GET /user`, and the two GraphQL draft/ready mutations.
- `--update [--open pulls.json] [--stacks stacks.json] [--remote R]` serves onto what is already open: a slice whose branch has an open PR keeps it and gets a `PATCH` for each of base, title, body that differs (an app's footer on the body is kept); a missing one is created; the Stack is kept, extended with `add`, or unstacked and made again. Every difference is named (also an open PR on a slice's branch no slice serves). `--remote R` compares each slice's tree with `R/<branch>`.
- PR state lives in the plan: `draft`, `assignees`, `reviewers`, `labels` per slice (absent = not managed). Serving makes GitHub match (REST for assignees, reviewers, labels; GraphQL `markPullRequestReadyForReview` / `convertPullRequestToDraft` for draft, the one thing REST cannot set).
- `[fridge] never = [...]` is what no slice may serve; `plan --from-pr-records` writes `pr/**`, `.qual`, `**/.qual`, `CLAUDE.md~qualifier` (or `--never SEL`). (`.qual` files are records of the separate `qualifier` review tool; docs/qualifier.md describes how a slice proves records. That document says itself it is a convention no code enforces.)

## Reading GitHub (`cake fetch`, `cake status`)

cake is the one reader of GitHub in the workflow; both verbs go through cake-gh (`--github gh`, the default, or a fakehub), GET only, and only for the plan's slice branches. Lists are read 100 a page until a short page.
- `cake fetch --github-repo o/r [--out pulls.json] [--stacks stacks.json]` writes the open PRs of the plan's slices (and the stacks they are in) as the raw `GET …/pulls?state=open` / `…/stacks` arrays that `ice --check --open` and `serve pr --update --open` read (pulls to stdout without `--out`). Files are written by temp file and rename.
- `cake status --github-repo o/r [--json]` says per slice: PR number, state, draft, `mergeable` and `mergeable_state`, every check of the head commit with its conclusion (marked `required` when the branch's rules require it; a required check that has not run is `missing`), and the review decision (APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, NONE; derived from the reviews and requested reviewers).

## Dependencies between slices (`cake deps`)

`cake deps` lists what a slice needs from a later owner, read lexically from the Rust hunks:
- a name it uses that only a later slice defines (an item new to the wip, in the same crate's `src/`);
- a `pub` field it adds whose initializers, inside existing `S { … }` literals, sit in later slices or the fridge.

Each dependency comes with the `cake move` that fixes it. `cake ice` refuses a plan that has any (so `ice --check` and `serve` do too).

## After a landing (`cake sync`)

`cake sync [--onto REF] [--apply]` says which slices REF (default: the plan's base) now has. The match is by content, not by order or PR: for every path a slice changes in cake.lock, REF holds what that slice, or one above it, left there (a root `Cargo.toml`/`Cargo.lock` also matches the workspace `cake bake` derived). The plan shrinks only once the author has rebased the wip onto REF; cake never rewrites the wip. Then `--apply` drops the landed slices and their pins, re-points a slice that stood on a landed one, keeps each remaining slice's branch name (the new numbering must not rename an open PR's branch), sets `[meta] base` to REF and re-ices.

## Serving what moved (`cake watch`)

`cake watch --targets T --state D [--land]` makes one pass over the wip branches named in `T`. Each entry gives `repo`, `clone`, `branch` and `dir` (the cake's `plan.toml`, `cake.lock` and `cake.pins`). For each branch whose head is not the one last served, it:
1. syncs what landed;
2. ices the new head (a plan that no longer cuts the wip is reported, and nothing is sent);
3. unpins slices whose content moved;
4. bakes, gated by `[meta] gate`;
5. pushes the slice branches with a lease;
6. serves with `--update`.

With `--land`, it then lands the ready run. `empathic/*` is never watched. A scheduler (launchd) starts it; it does not poll.

## Shelf life

A slice is fresh until it is `stale_after` old, then stale: the default is 7 days (`[meta] stale_after`, or per slice; `14d` in the example above is an override). `cake ice` stamps each slice's `baked` time into cake.lock and re-icing keeps it. `show --foryou` lists the stale slices oldest first with land / fridge / toss. The fridge stops the clock (`[fridge] since = "YYYY-MM-DD"`). `toss` takes a slice out of the plan and logs it in `cake.oplog`; `undo` puts the last toss back; the wip is not rewritten.

## Naming

See docs/naming.md: `cake pin <slice>` / `unpin` (planning → pinned: PR ready, held still by `ice --check`); every body opens with a glance `n/m · outcome · phase` and the why in one sentence. Slice ids are stable (`Cake-Slice` trailer); a slice `outcome` makes the PR title `<n>/<m> <outcome>`; `[meta] branch` names new branches; an open PR keeps its head.

## GitHub wire types are generated

`crates/cake-gh/src/generated.rs` is generated, never edited: `crates/cake-gh/spec/github-subset.json` is the part of github/rest-api-description (pinned by commit) that cake reads and sends (pulls, reviewers, assignees, labels, stacks, merge-async, check-runs, branches) and `cargo run -p cake-gh-gen -- subset <api.github.com.json> <commit>` then `-- generate` (typify) rebuild both. A test regenerates and fails on any difference; recorded real replies (`crates/cake-gh/tests/golden`, re-recorded by `RECORD.sh`) must parse into the generated types, and every request body cake builds must be a value of its generated request type. The GraphQL draft/ready mutations are checked against an extract of GitHub's published GraphQL schema.

## Workspace

`crates/cake-core` (plan, hunks, resolve, ice/lock; no jj-lib), `crates/cake` (the CLI and its tests), `crates/cake-gh` (typed PR/Stack requests, `Fake` state machine, loopback client, fakehub), `crates/cake-gh-gen` (the generator), `crates/jj-verbs` (see "jj or git?"). cake's own CI (`.github/workflows/check.yml`) runs `cake ice --check` over `cake/self`, cake's history after the prototype cut by crate.

## License

MIT. See [LICENSE](LICENSE). Copyright (c) 2026 Robert DeLanghe.
