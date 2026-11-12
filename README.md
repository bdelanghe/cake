# cake

Workspace: `crates/jj-verbs` (the only crate that links jj-lib, pinned `=0.46.0`), `crates/cake-core`
(cut file, hunks, resolve, ice/lock, plan; no jj-lib), `crates/cake` (the CLI and its tests).

Cut a wip commit into ordered slices plus a fridge.

- `cake slice`  patch + tree per slice (plan: cake/slice/pr.toml)
- `cake ice`    slices + fridge rebuild wip exactly (every hunk once, tree identical): the cake is iced, or not iced; writes cake.lock
- `cake ice --check`  read-only CI gate: writes nothing; fails unless iced and cake.lock matches. cake's own CI
  (`.github/workflows/check.yml`) runs it over `cake/self`, cake's history after the prototype cut by crate
- `cake crumbs` why a cake is not iced: the hunks nobody claimed
- `cake fridge` what is held back and why (plan table `[fridge]`; `[box]` and `[hold]` still parse)
- `cake list`   hunks with ids; select one with `path#id`
- `cake plan`   draft a cut file from the wip (one slice per top-level directory), iced as written
- `cake show`   the whole cake: every owner with its hunks, and whether it is iced
- `cake move <path#id> <owner|fridge>`  send one hunk elsewhere; re-ices; refuses (plan untouched) if the result is not iced. Comments in the plan are not kept.

Every verb takes `--json` (one JSON value on stdout, same data as the text).

- `cake serve pr --github-repo o/r --dry-run`  print the GitHub requests (one PR per slice, one native Stack per chain); sends nothing. Only an iced cake is served.
- `cake serve pr --github-repo o/r --github http://127.0.0.1:PORT`  send them to a local fakehub (loopback http only; no token, no TLS).
- `cake serve pr --github-repo o/r --github gh [--update] [--dry-run]`  real GitHub, through the GitHub CLI (`gh api`):
  gh reads its own token at run time; cake never reads, holds or stores one. State is read per slice branch
  (`GET .../pulls?head=owner:branch`, then `GET .../stacks?pull_request=N`), so a repo with many open PRs is read
  exactly. Before sending anything, every slice's branch must be on GitHub (`GET .../branches/{b}`) at the same
  tree as the local baked branch, else nothing is sent (a commit GitHub rewrote with the same tree is reconciled; see
  docs/signing.md). Push the baked branches first. A GraphQL `errors`
  reply stops the run.
- `cake serve pr ... --update [--open pulls.json] [--stacks stacks.json] [--remote R]`  serve onto what is already
  open (recorded `GET .../pulls?state=open` and `GET .../stacks` replies, or the fakehub): a slice whose branch has an
  open PR keeps it and gets a `PATCH` for each of base, title, body that differs (an app's footer on the body is
  kept); a missing one is created; the Stack is kept, extended with `add`, or unstacked and made again. Every
  difference is named (also an open PR on a slice's branch no slice serves). `--remote R` compares each slice's
  tree with `R/<branch>`: same, differs, missing. `--bodies` prints each derived title and body.
- The PR body is derived, never copied: prose from the commits in `base..wip` that change only the slice's files
  (outside the fridge; `wip:` and `HOLD` commits are private and never prose), the lead commit's subject as the
  title (else the plan's), then the stack position and base, the files with their sizes, the `#[test]` functions
  the slice adds, and the plan's `proves`. A squashed wip has no per-slice commit, and the body says so.
- The PR's state lives in the plan: `draft`, `assignees`, `reviewers`, `labels` per slice (absent = not managed).
  Serving makes GitHub match (REST for assignees, reviewers, labels; GitHub's GraphQL `markPullRequestReadyForReview`
  / `convertPullRequestToDraft` for draft, the one thing REST cannot set). `cake ice --check --github-repo o/r
  --open pulls.json [--stacks stacks.json]` fails when GitHub has drifted from what the cake derives.
- `cake plan --from-pr-records <dir> --linear`  as `pr/cut.sh` cuts: each record on the one before; title, paths,
  `draft = true` (as `pr/open.sh` opens) and the record's `## Proves` items move into the plan; the record's text is
  not the body. The ids are the branch names (`head_prefix = ""`).
- `cake bake [--apply]`  the slice branches, generated from the one wip commit (the wip is never rewritten): one
  commit per slice, stacked from the base in plan order, its tree the slice tree `ice` proves (so the top slice plus
  the fridge is the wip's tree), its message the slice's `title` and `prose` (the plan owns the prose; `plan
  --from-pr-records` seeds it once from each record's `## Why` and `## What changes`). Author, committer and dates
  are the wip commit's and nothing is signed, so the same wip and plan give the same commits: a branch moves only
  when its slice or one below it changed. A dry run prints new / same / moves per branch; `--apply` points the
  local branches. Nothing is pushed. `serve pr` takes each slice's title and prose from the same message.
  A slice tree with a root Cargo `[workspace]` gets its own: `members` keeps the crates the slice has, `Cargo.lock`
  is the wip's pruned by `cargo metadata --offline` (no version moves), and the workspace must load
  (`cargo metadata --offline --locked`) or the slice is refused; `--gate` runs the plan's `[meta] gate` (or
  `--gate-cmd CMD`) in every slice's tree. Every slice is checked and the ones that do not build are listed together.
- `[fridge] never = [...]`  what no slice may serve (selectors as in `take`, plus `path~text`: the hunks of `path`
  whose changed lines contain `text`). It is the fridge's; a slice that claims it is a problem, so `ice` and
  `ice --check` fail. `plan --from-pr-records` writes `pr/**`, `.qual`, `**/.qual`, `CLAUDE.md~qualifier` (or
  `--never SEL`, repeated) and narrows a record's selectors around them (exact paths, or hunk ids for a file that is
  only partly never served).

## Built / not built

Built: slice, ice (+ `--check`, cake.lock), crumbs, fridge, list, plan, show, move, `--json` on all of them,
`serve pr` (dry run, and against fakehub), the `cake-gh` crate (typed PR/Stack requests, `Fake` state
machine, loopback client), and `fakehub` (`cargo build -p cake-gh --features fake --bin fakehub`;
binds 127.0.0.1 only; the PR and Stack routes, `GET /user`; GraphQL answers "operation X is not
implemented"). The GitHub shapes are checked against GitHub's OpenAPI description (github/rest-api-description
c66e298: PR create/update/list and the native Stack API: create, list, get, add, unstack) and against
recorded real responses, in `crates/cake-gh/tests/golden` (`RECORD.sh` re-records them; nothing there is
written by hand).

Also built: the hunk query as a library, `jj_verbs::hunks` (hunk model and ids ported from jj-hunk, the query
language, jj-hunk's JSON/YAML spec, `Jj::file_changes/select/list/tree_with` over jj-lib trees; see
crates/jj-verbs/NOTICE). The predicate semantics are my reading (jj-hunk 0.3.0 has no query language) and
are written at the top of `hunks/query.rs`. Shelf life: a slice is fresh under 7 days and stale from 7
(`[meta] stale_after = "14d"`, or per slice); `cake ice` stamps each slice's `baked` time into cake.lock and
re-icing keeps it; `show --foryou` lists the stale slices oldest first with land / fridge / toss; the fridge
stops the clock (`[fridge] since = "YYYY-MM-DD"`) and `show --fridge` asks "still want this?" after 90 days.
`toss <slice|fridge> [--apply]` (a dry run first; `--apply` takes it out of the plan and logs it in
`cake.oplog`; `undo` puts the last toss back) and `new --from-pop <dir>` (drafts a plan on the pop's stand,
refuses a pop that edited a stick file; the `.cake-pop.toml` keys `stand` and `stick` are UNVERIFIED).

Not built: `serve pr --test`,
`serve pop <slice> [--remote] [--reroot]` (replaces serve subtree), `consume <pop>`, `stand`, `torte`,
`cake mcp`, `cake ui`, the CLI using the hunk query (it still selects by `path#id` with git; plan `hunks =`,
lock pinning by `lines()`; `Jj::split` and `Jj::squash_into` exist as library calls and no verb uses them yet,
`squash_into` only into a parent), toss at the jj level (abandoning
changes, bookmarks, closing PRs: there are no jj changes or bookmarks yet, so toss edits the plan and the
wip is not rewritten), the age from the PR's `created_at` (the shelf uses the lock's `baked` time),
fakehub's GraphQL operations, reviews and checks, `xtask dev-review`. There are no pop export/import verbs.
There is no `taste`: CI on each stacked PR covers it. See toolpath pr/112.

## OPEN question (design call, Bobby): what does `cake plan` draft for independent directories?

Today it drafts ONE linear chain: each slice stacks on the one before. Measured on the real wip
(origin/wip/bdelanghe d8a528b9 vs origin/main): 14 top-level directories become a 14-PR stack in fakehub.

- Option A (today): one chain. One stack, simple review order. Consequence: a native Stack merges
  bottom-up only, so the 14th PR cannot land before the 13 below it, though the directories do not depend
  on each other; one blocked bottom PR holds all the rest.
- Option B: every directory slice gets `base = "main"` (its own PR on the trunk, no stack), and only
  slices that really build on each other are chained. Consequence: PRs land independently; the user must
  name the real dependencies (or `plan` must infer them, which it cannot yet); `ice`'s tree check is
  still cumulative in order, so independence is a PR-structure property only.

No default has been changed; the tests pin option A.

Known limits: `ice` applies slices cumulatively in order, so a slice based on the trunk is independent as a
PR but not in the tree check. `cake plan` drafts one linear chain; independent directories would better be
`base = "main"` slices (stacks merge bottom-up only).

## Naming

See docs/naming.md: `cake pin <slice>` / `unpin` (planning → pinned: PR ready, held still by `ice --check`); every body opens with a
glance `n/m · outcome · phase` and the why in one sentence. Slice ids are stable (`Cake-Slice` trailer); a slice `outcome` makes the PR title `<n>/<m> <outcome>`
(budget `[meta] title_words`, default 6, enforced by `ice`); `[meta] branch` names new branches; an open PR keeps its head.

## GitHub wire types are generated

`crates/cake-gh/src/generated.rs` is generated, never edited: `crates/cake-gh/spec/github-subset.json` is the part of
github/rest-api-description (pinned by commit) that cake reads and sends — pulls, reviewers, assignees, labels, stacks,
merge-async, check-runs, branches — and `cargo run -p cake-gh-gen -- subset <api.github.com.json> <commit>` then
`-- generate` (typify) rebuild both. A test regenerates and fails on any difference; recorded real replies must parse
into the generated types, and every request body cake builds must be a value of its generated request type. The
GraphQL draft/ready mutations are checked against an extract of GitHub's published GraphQL schema.

## Dependencies between slices (`cake deps`)
`cake deps` lists what a slice needs from a later owner, read lexically from the Rust hunks:
- a name it uses that only a later slice defines (an item new to the wip, in the same crate's `src/`);
- a `pub` field it adds whose initializers, inside existing `S { … }` literals, sit in later slices or the fridge.
Each dependency comes with the `cake move` that fixes it. `cake ice` refuses a plan that has any (so `ice --check` and `serve` do too).

## Reading GitHub (`cake fetch`, `cake status`)
cake is the one reader of GitHub in the workflow; both verbs go through cake-gh (`--github gh`, the default, or a fakehub), GET only, and only for the plan's slice branches.
- `cake fetch --github-repo o/r [--out pulls.json] [--stacks stacks.json]` writes the open PRs of the plan's slices (and the stacks they are in) as the raw `GET …/pulls?state=open` / `…/stacks` arrays that `ice --check --open` and `serve pr --update --open` read (stdout without `--out`).
- `cake status --github-repo o/r [--json]` says per slice: PR number, state, draft, `mergeable` and `mergeable_state`, every check of the head commit with its conclusion (marked `required` when the branch's rules require it; a required check that has not run is `missing`), and the review decision (APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, NONE, derived from the reviews and requested reviewers).

## Landing (`cake land`)
`cake land --github-repo o/r --github gh [--apply]` is a bors-style queue. It takes the longest run, from the bottom of the plan's first
chain, of slices whose PR is open, pinned (`cake pin`), not a draft, and green (every check run of its head commit
succeeded). The bottom PR must be on the trunk. It lands that run with ONE `PUT …/pulls/{top}/merge-async`
(`merge_method = squash`, `sha` = the top head as checked). GitHub signs the squash (docs/signing.md) and refuses it if
the head moved after the check. Without `--apply` it is a dry run that names why each waiting slice waits.

`--accept-failed ci-definition --approval <chitin msg id>` lands past exactly one check, ci-definition, which fails by
design on any change to `.github`. It does so only on Bobby's approval and records it as loudly as it can.
- The approval must be from `bobby`, verified by his key or passkey in chitin's flow log.
- It must name the sha256 of the plan as approved: the `serve pr --dry-run` plan with no pins.
- Every slice must be pinned, and every other check green.
- The squash then passes the rules (`bypass_rules`). The record is printed, appended to `~/.local/state/cake/land-audit.jsonl`
  (or `--state`), posted as a comment on the PR that lands, and carried in the squash commit's message.

## After a landing (`cake sync`)
`cake sync [--onto REF] [--apply]` says which slices REF (default: the plan's base) now has. The match is by content,
not by order or PR: for every path a slice changes in cake.lock, REF holds what that slice, or one above it, left there
(a root `Cargo.toml`/`Cargo.lock` also matches the workspace `cake bake` derived). The plan shrinks only once the author
has rebased the wip onto REF; cake never rewrites the wip. Then `--apply` drops the landed slices and their pins,
re-points a slice that stood on a landed one, keeps each remaining slice's branch name (the new numbering must not
rename an open PR's branch), sets `[meta] base` to REF and re-ices. When every slice has landed, the cake is eaten.

## Serving what moved (`cake watch`)
`cake watch --targets T --state D [--land]` makes one pass over the wip branches named in `T`. Each entry gives `repo`,
`clone`, `branch` and `dir` (the cake's `plan.toml`, `cake.lock` and `cake.pins`). For each branch whose head is not
the one last served, it:
1. syncs what landed;
2. ices the new head (a plan that no longer cuts the wip is reported, and nothing is sent);
3. unpins slices whose content moved;
4. bakes, gated by `[meta] gate`;
5. pushes the slice branches with a lease;
6. serves with `--update`.
With `--land`, it then lands the ready run. empathic/* is never watched. launchd or the lander starts it; it does not
poll.

## License
MIT. See [LICENSE](LICENSE). Copyright (c) 2026 Robert DeLanghe.
