# cake

Workspace: `crates/jj-verbs` (the only crate that links jj-lib, pinned `=0.46.0`), `crates/cake-core`
(cut file, hunks, resolve, ice/lock, plan; no jj-lib), `crates/cake` (the CLI and its tests).

Cut a wip commit into ordered slices plus a fridge.

- `cake slice`  patch + tree per slice (plan: cake/slice/pr.toml)
- `cake ice`    slices + fridge rebuild wip exactly (every hunk once, tree identical): the cake is iced, or not iced; writes cake.lock
- `cake ice --check`  read-only CI gate: writes nothing; fails unless iced and cake.lock matches
- `cake crumbs` why a cake is not iced: the hunks nobody claimed
- `cake fridge` what is held back and why (plan table `[fridge]`; `[box]` and `[hold]` still parse)
- `cake list`   hunks with ids; select one with `path#id`
- `cake plan`   draft a cut file from the wip (one slice per top-level directory), iced as written
- `cake show`   the whole cake: every owner with its hunks, and whether it is iced
- `cake move <path#id> <owner|fridge>`  send one hunk elsewhere; re-ices; refuses (plan untouched) if the result is not iced. Comments in the plan are not kept.

Every verb takes `--json` (one JSON value on stdout, same data as the text).

- `cake serve pr --github-repo o/r --dry-run`  print the GitHub requests (one PR per slice, one native Stack per chain); sends nothing. Only an iced cake is served.
- `cake serve pr --github-repo o/r --github http://127.0.0.1:PORT`  send them to a local fakehub (loopback http only; no token, no TLS).

## Built / not built

Built: slice, ice (+ `--check`, cake.lock), crumbs, fridge, list, plan, show, move, `--json` on all of them,
`serve pr` (dry run, and against fakehub), the `cake-gh` crate (typed PR/Stack requests, `Fake` state
machine, loopback client), and `fakehub` (`cargo build -p cake-gh --features fake --bin fakehub`;
binds 127.0.0.1 only; PR/Stack routes, `GET /user`, `GET .../stacks`; GraphQL answers "operation X is
not implemented"). All GitHub request/response shapes are UNVERIFIED: they come from notes and gh-stack's
endpoint names, not GitHub's OpenAPI description.

Not built: `serve pr` against real GitHub (no TLS client, no token handling), `serve pr --test`,
`serve pop <slice> [--remote] [--reroot]` (replaces serve subtree), `consume <pop>`, `stand`, `torte`,
`toss`, `new --from-pop`, stale/shelf-life, `cake mcp`, `cake ui`, the hunk query (`jj_verbs::hunks`), jj-lib
hunk selection (the CLI still uses git for hunks; jj-verbs only does the file-level check), fakehub's
GraphQL operations, reviews and checks, `xtask dev-review`. There are no pop export/import verbs.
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
