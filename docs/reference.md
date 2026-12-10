# cake reference

<img src="../assets/tagline.png" alt="one commit. many PRs. nothing lost." width="300">

The README has the idea and a dry-run quick start. This is the rest. Merging, approvals and the watcher are in [landing.md](landing.md).

## The pipeline, in order

1. **Plan.** `cake plan` drafts the **cut** (a TOML file, default `cake/slice/cut.toml`; `cake/slice/pr.toml`, its first name, is read when only it exists) from the wip, the batter: one slice per top-level directory, each standing on the trunk. A slice that needs another is chained onto it (`cake deps`). Edit it; `cake move <path#id> <slice|fridge>` sends one hunk elsewhere. The wip is `--wip` (default `HEAD`), the base `--base` (default: the plan's `[meta] base`, else `main`).
2. **Ice.** `cake ice` proves the cut lossless and writes `cake.lock`. `cake crumbs` says which hunks nobody claimed; `cake deps` what a slice needs from a later one. `cake ice --check` is the read-only CI gate.
3. **Bake.** `cake bake --apply` makes one local branch per slice from the wip (nothing is pushed).
4. **Push** the slice branches (you, or `cake watch`; `cake serve` never pushes).
5. **Serve.** `cake serve pr --github-repo o/r --dry-run`, then `--github gh`: one PR per slice, one native GitHub Stack per chain. Run again with `--update` after anything moves.
6. **Plate.** `cake plate <slice>` (or `cake pin`, its first name) says a slice is done planning: it is plated, its PR is marked ready and `ice --check` holds it still. `cake unplate` (or `unpin`) frees it.
7. **Watch GitHub.** `cake fetch` and `cake status` read the PRs, checks and reviews.
8. **Land.** `cake land --github-repo o/r --github gh --apply` merges the ready run from the bottom (landing.md).
9. **Sync.** After the author rebases the wip onto the trunk, `cake sync --apply` drops what landed. When every slice has landed, the cake is eaten.

## The plan file

One file holds the cut. Its default path is `cake/slice/cut.toml` (`--plan`; `cake/slice/pr.toml` when only that exists); `cake watch` reads `<dir>/plan.toml`. (An older name for it was "cut file"; the code type is `Cut`.) A small one:

```toml
[meta]
base = "main"                   # what the slices are cut against
gate = "cargo test"             # `bake --gate` runs it in every slice's tree
check = "cargo test {crates}"   # `cake fix` runs this in every slice's own tree; {crates} -> -p <name>
check_reads = [".gitleaks.toml"]  # read from a slice's OWN tree by an external tool, not by `check`
stale_after = "14d"             # default 7d; a slice may set its own

[meta.check_provides]
qualifier = "pr/cli"            # a tool only pr/cli's own hunk installs; hidden from PATH elsewhere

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
check = "cargo test {crates} -- --include-ignored"  # this slice's own check, not [meta] check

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
| | `check` | command `cake fix` runs in every slice's own tree, in plan order, cached by its tree; `{crates}` becomes `-p <name>` for every crate the slice's tree has |
| | `check_provides` | `tool = "<selector or slice id>"`: a tool the check needs that only that owner's hunk installs; hidden from `PATH` for a slice whose chain lacks it |
| | `check_reads` | paths an external tool reads from a slice's own pushed tree (gitleaks' `.gitleaks.toml`); `fix` moves a missing one back into the slice that needs it |
| | `stale_after` | age after which a slice is stale (`7d` default; `45s`, `90m`, `36h`, `2w` also parse) |
| | `head_prefix` | branch name prefix (default `cake/`) |
| | `branch` | branch name template: `{n}` place, `{id}`, `{slug}` (first three words of `outcome`) |
| | `title_words` | most words in an `outcome` (default 6; `ice` fails a longer one) |
| `[[slice]]` | `id`, `title` | required |
| | `take` | what it owns: path globs, `path#id` for one hunk |
| | `selects` | named selectors (`cake/selectors/<name>.toml`): it owns the changed lines inside what they find; beside `take` or instead of it (see "Named selectors") |
| | `base` | the earlier slice it stands on, or the trunk; absent = the previous slice |
| | `commit` | the slice is a whole commit of the wip's history (its tree is that commit's tree) |
| | `outcome`, `prose`, `proves` | PR title, baked commit body, the claims it proves |
| | `draft`, `assignees`, `reviewers`, `labels` | PR state; absent = cake leaves it alone |
| | `head` | pin the branch name of an already-open PR |
| | `body` | a body for the PR before derivation; `serve pr` replaces it with the derived one |
| | `stale_after` | this slice's own threshold |
| | `check` | this slice's own check, overriding `[meta] check`; `""` means it has none |
| `[fridge]` | `take`, `why`, `since` | held-back hunks, the reason, the date they were put there |
| | `never` | selectors no slice may serve (`path~text` matches hunks of `path` whose changed lines contain `text`) |

(`[box]` and `[hold]` still parse as `[fridge]`.) The **owner** of a changed line is the slice, or the fridge, whose `take` (or a slice's `selects`) claims it (below).

### What a plan owns: changed lines

The atom is a **changed line** of `git diff -U0 base wip`: a removed line, named by its line number in the base (`path:-N`), or an added line, named by its line number in the wip (`path:+N`). A change with no lines of its own (a binary file, a rename or mode change alone, an empty file created or deleted, a submodule) is one atom, named `path#id`. Each atom has exactly one owner: the one whose selector claims it most strongly. A hunk or line selector, or a line a named selector selects, beats an exact path, which beats a glob. Two owners that claim a line equally contest it, and plan order never settles that.

| selector | claims |
|---|---|
| `dir/**`, `*.rs` | every changed line of the files the glob matches |
| `path` | every changed line of the file |
| `path#id` | every changed line of one hunk |
| `path~text` | every changed line of each hunk of `path` whose changed lines contain `text` |
| `path:+N`, `path:+N-M` | the added lines with those wip line numbers |
| `path:-N`, `path:-N-M` | the removed lines with those base line numbers |

Line selectors are for tests and tools. `cake deps` names a split hunk's lines with them, and `cake move` takes them. `crumbs`, `ice` and `show` name lines nobody claimed, lines two owners contest, and lines an owner holds of a split hunk, as `path:-N path:+N-M in path#id`. When the lines are the whole hunk, they name it `path#id`, as before.

**How a step's tree is built.** The slices and then the fridge apply in order on the base. A file changed line by line is rewritten whole at each step, from its base content and the changed lines applied so far. Outside its hunks the file is the base's. In each hunk's place it holds **the old lines not yet removed, in base order, followed by the added lines applied so far, in wip order**. A slice that holds a replace hunk's added lines but not its removed ones therefore shows both, old above new. A slice that holds only the removed lines deletes them. A line with no final newline (`\ No newline at end of file`) gets one while another line follows it: the base's last line, kept while lines are added after it. With every line applied the file is the wip's, byte for byte (CRLF included).

A file keeps its base path and mode until one of its lines is applied. From then on it has the wip's path (a rename) and mode. A deleted file stays at its base path and mode, holding the lines not yet removed, until its last line is removed. A created file appears with its first applied line. Whole-file atoms and submodule changes are applied with `git apply`.

### Named selectors (`selects`)

A slice can name selectors beside `take`, or instead of it: `selects = ["retry-budget"]`. Each is one file, `cake/selectors/<name>.toml`, read from the checkout (docs/selectors.md, "A selector"):

| key | meaning |
|---|---|
| `name` | the file's name, without `.toml` |
| `record` | required: the 64-hex origin id of the qualifier record the selector must find |
| `side` | `after` (added lines), `before` (removed lines) or `both` (the default) |
| `[[find]]` | one or more, ORed: `engine = "tree-sitter"`, `lang`, `query`, and optional `paths` (a glob, or a list of globs) |
| `[witness]` | `run`: the command that will prove it (parsed; not run yet) |

`lang` is `rust`, `typescript`, `tsx`, `python`, `nix`, `markdown` or `toml`. `query` is a tree-sitter query. Its `@item` capture is what it selects; other captures serve text predicates such as `#eq?` and `#match?`. A find searches each changed text file of its language (by extension) that its `paths` match: the wip's content for added lines, the base's for removed lines. Each `@item` node is a span of whole lines. A match in a file the diff creates (or deletes) spans the whole file.

The **selection** is the base..wip changed lines inside the spans. An empty selection, the red state of code not written yet, is not an error: `cake select` and `ice` show it, and nothing fails. A selected line ranks as a line selector. It beats an exact path and a glob, in a slice or in the fridge. It contests another owner's line selector, hunk id or selector on the same line; one slice claiming a line twice is no contest. `[fridge] never` still refuses a slice what it names. Whole-file atoms (`path#id`) are never selected: `take` claims them.

`cake.lock` records each resolution under `[[selectors]]`: `name`, `file_sha256`, `engine`, `versions` (ast-grep-core, tree-sitter and each grammar used), `inputs_sha256` (over the file hash, the versions and each searched file's blob), `spans`, `lines`, `selected_sha256` and `selected` (each selected line as `<key> path:+N`, the key the first 16 hex digits of the sha256 of its text; a lock written before this field still reads). `cake ice`, `show`, `crumbs`, `deps` and `select` reuse a record whose `inputs_sha256` still matches, without parsing. `ice --check` re-resolves every selector and fails when a record differs, naming the selector and what changed. `ice` prints one line per selector, for example `selector retry: 2 changed lines in 2 spans; lock record reused`. `cake select <name>` prints:

```
retry: 2 changed lines in 2 spans; record abababababab, side both, resolved
span src/lib.rs:-5-7
span src/lib.rs:+5-7
src/lib.rs:-6	    n * 2
src/lib.rs:+6	    n.min(5)
```

#### Writing a selector with `cake red`

`cake red <kind> <loc> <msg> --selector <name>` (docs/selectors.md, build step 2) records the qualifier record in a temporary worktree of the base branch and writes `cake/selectors/<name>.toml` beside it, in the one commit that holds the `.qual` (`crates/cake-core/src/red.rs`). Its one find is the item at `<loc>` (`path:N` or `path:N:M`) in the base: the innermost definition the grammar's own tags query (`tags.scm`, its `@definition.*` captures) finds whose lines hold the location, written as that definition's kind and name, with `paths` the file and `side` the default:

```toml
name = "retry-bounded"
record = "<the record's 64-hex id>"

[[find]]
engine = "tree-sitter"
lang = "rust"
query = '''(function_item name: (identifier) @name (#eq? @name "retry_budget")) @item'''
paths = "src/lib.rs"
```

At the base its selection is empty (red). Once the wip stands on the new base and changes that item, the selection holds those lines. The Rust, Python, TypeScript and TSX grammars ship a tags query; the Nix, Markdown and TOML ones do not. There, as for a location without a line, a file the base lacks, a line no item holds or a name the base already has, `cake red` refuses before it records anything: record without `--selector` and write the selector by hand. The base must be a local branch that no checkout has; the commit stays local.

### Pressure

When a slice selects, every resolve compares each selection with its record in the lock on disk (`--lock`, default `cake.lock`), as docs/selectors.md ("Pressure") lays out (`crates/cake-core/src/pressure.rs`):

| Signal | When | Lines |
|---|---|---|
| **vanished** | the lock's record held lines and the selection holds none | as the lock numbered them; shown first |
| **empty** | the selection holds no line (red, work to do) | none |
| **first** | it holds lines and the lock has no record with `selected` to compare with | as the diff numbers them |
| **grew** | lines it holds that the record did not, with the spans they are in | as the diff numbers them |
| **shrank** | lines the record held that it does not; no witness verdict (witnesses are build step 4) | as the lock numbered them |
| **overlap** | a contest on lines a selection holds, with the other claims (`<selector> in <slice>`, `take in <slice>`) | as the diff numbers them |
| **crumbs** | lines a selecting slice holds only through `take`; and lines no owner claims (`cake crumbs`) | as the diff numbers them |

Lines are compared by path, side and text key, never by number: a rebase that only moves lines is no change, an edited line is one line gone and one new, and a renamed file reads as grew and shrank. Only overlap refuses `ice` (it is resolve's contest); a line no owner claims still refuses it, as before; every other signal is information. A plan with no `selects` has no pressure.

- `ice` prints the table after its `selector` lines (`pressure: none` when there is nothing to say), on a refusal too; `--json` adds `pressure`, the rows.
- `show` prints a `pressure` section with each slice's rows (and `no owner`); `--json` adds `pressure`, a list of `{slice, rows}`.
- A selecting slice's PR inputs hash (`qual::Fields::inputs`, `cake-pr/2`) covers the selector files, their spans and line counts, and its grew, shrank, vanished and overlap rows against the lock on disk; a slice that only takes hashes as before. Neither the selectors nor the hash are printed in the PR text.
- A slice's PR body (`crates/cake-core/src/qual.rs`) is for a person reading it in a minute: its intent's detail (the why) first, then one line per claim, at most 150 words. Only records tagged `slice:<id>` are the slice's claims, whatever file they are about; the intent is the one tagged `slice:<id>`, else an untagged intent on a file the slice changes. No headers, no title repeated, no stack counter, no file table or test list, no hashes, record ids or hidden comments.

## Verbs

Every verb but `unpin`, `signed-serve`, `passkeys`, `serve ui` and `hub proxy` takes `--json` (one JSON value on stdout, the same data the text shows). Status: **built** (on main, tested), **partial**, **in review**, **not built**.

| verb | what it does | status |
|---|---|---|
| `plan` | draft a plan from the wip (see "Chains") | built |
| `plan --from-pr-records <dir> [--linear] [--never SEL]` | draft it from PR records: per-PR notes `NN-<slug>.md`: a line starting `Paths (` followed by a fenced block of jj fileset patterns, and optional `## Proves`, `## Why`, `## What changes` (HOLD.md's Paths block = the fridge); `--linear` stacks each on the one before | built |
| `slice` | each slice's patch and tree into `--out` | built |
| <img src="../assets/verb-ice.png" alt="cake ice: the cake mascot in sunglasses among ice crystals, with a green check mark" width="110"><br>`ice`, `ice --check` | prove the cut lossless, write `cake.lock`; `--check` is read-only and fails unless iced and `cake.lock` matches (with `--github-repo o/r --open pulls.json [--stacks stacks.json]` also if GitHub drifted from what cake derives) | built |
| <img src="../assets/verb-show.png" alt="cake show: the cake mascot reading a map of a branching diagram" width="110"> <img src="../assets/verb-fridge.png" alt="cake fridge: the cake mascot resting beside an open fridge holding two slices" width="110"><br>`crumbs`, `fridge`, `list`, `show` | unclaimed hunks; the fridge and why; every hunk with its id; the whole cake | built |
| <img src="../assets/verb-move.png" alt="cake move: the cake mascot pushing a purple block marked with a right arrow" width="110"><br>`move <path#id> <slice\|fridge>` | send one hunk elsewhere; re-ices, leaves the plan alone if the result is not iced (comments in the plan are not kept) | built |
| `deps` | what a slice needs from a later one, and the `move` that fixes it | built |
| `select <name>` | read-only: a named selector's spans, then each changed line inside them (`path:-N`, `path:+N`) with its text; an empty selection is shown and exits 0 (see "Named selectors") | built |
| `red <kind> <loc> <msg> [--selector <name>]` | record what must become true before the code exists (qualifier.md): `qualifier record` in a temporary worktree of the base branch (`--base`, else the plan's `[meta] base`, else `main`), then one local commit onto it holding the `.qual` alone; `--selector` writes `cake/selectors/<name>.toml` into the same commit, empty at the base (see "Writing a selector with `cake red`"). Never pushes (cake#178) | built |
| `fix [--apply] [--cache-dir D] [--no-cache] [--max-rounds N] [--only SLICE] [--check-timeout SECS]` | place hunks so every slice's own `[meta] check` passes (see "Placing hunks dynamically") | built |
| `pin`, `unpin` | mark a slice done planning / planning again (`cake.pins`) | built |
| <img src="../assets/verb-bake.png" alt="cake bake: the cake mascot in a chef's hat holding a spatula beside an oven baking three slices" width="110"><br>`bake [--apply] [--only SLICE]` | the slice branches from the wip (see "Baking") | built |
| <img src="../assets/verb-serve-pr.png" alt="cake serve pr: the cake mascot in headphones at a laptop beside three pull requests, two with green checks and one with a heart" width="110"><br>`serve pr` | PRs and Stacks: `--dry-run`, `--github gh`, `--github http://127.0.0.1:PORT` (a local fakehub), `--update`, `--expect-plan SHA256`, `--only SLICE`, `--remote R`, `--bodies` | built |
| `serve ui` | a read-mostly, loopback-only HTTP view, the cake shop, every page under one layout and one set of rules (at most 12 links a screen, a name for everything, no dead link; whatever does not fit one screen is one turn of a rotary away, never a count): `/` the shop window of one baker (an owner of a configured target; `?baker=`, `&page=`): the cake of the day (the first thing that needs you) and the baker's cakes, each drawn from a hash of its name and really sliced (a served slice is a piece gone, the cut showing rainbow layers), read from `shop-<owner>.json` beside the targets file — never a live GitHub call; `/attention` what needs you, one thing a screen; `/how` how cake works; `/c/<owner>/<name>` a cake with no target here, from the snapshot; `/t/N` a target's slices (each drawn, each a link) and its drift from GitHub, in words, not raw JSON; slices, fridge, pins; status marks: lock = pinned, check = iced, snowflake = fridge | built (#56) |
| `ui parts --out DIR` | dev-only: writes `ui.css` plus one HTML fragment per UI component and state that `parts.rs` names, rendered by the exact functions `serve ui`'s pages call, from fixtures, plus a `parts.json` index and `generator.json` (the layers, parts, moods and rules a cake is made by) and `guide.json` (when to use each component) — feeds `design/storybook/` (design/README.md). Left out of the printed usage above on purpose | built |
| `fetch --github-repo o/r [--out F] [--stacks F]` | the plan's open PRs and stacks, exactly what `ice --check --open` and `serve pr --update --open` read | built |
| `status --github-repo o/r` | per slice: PR, state, draft, mergeable, checks (required or not), review decision | built |
| `shop [--owner O] [--branch B] [--html FILE]` | every repo of the owner with the branch: ahead/behind its default branch, last commit, your open PRs, the slices in its committed plan, its other `wip/` branches | built |
| `hook pre-tool-use [--log FILE] [--reads-log FILE]` | log-only, run by the Claude Code plugin in `plugin/`: one `PreToolUse` event on stdin; for a `Bash` call, one JSON line per git, gh or jj write verb (tool and verb words, never arguments) appended to `$XDG_STATE_HOME/cake/vcs-writes.jsonl`. Prints nothing, refuses nothing, exits 0 on any input (plugin/README.md). A `gh` call that reads GitHub (`gh pr view`, `gh pr checks --watch`, `gh api` GET) goes the same way to a second log, `--reads-log FILE` (default `gh-reads.jsonl` beside the first): every such call spends the hourly limits all sessions share, and the log counts who still reads by hand. Only verbs on a fixed read list are logged, so it is a lower bound; `gh api graphql` is a POST and stays in the write log. | built |
| `budget [--for background\|key-run] [--pool rest\|graphql] [--json]` | read-only: what is left of GitHub's hourly REST and GraphQL limits, and whether this caller may spend it; exit 0 go, 1 wait, 2 could not read (see "Reading GitHub") | built |
| `hub proxy [--socket PATH] [--listen 127.0.0.1:PORT] [--upstream URL] [--upstream-timeout SECS] [--log FILE]` | a logging passthrough to GitHub: names each caller, forwards the call under the hub's own token, logs one JSON line of what it spent; `GET /_cake/spend` gives the last hour's totals. Lets in only this user (and, on TCP, a caller with the hub's key); holds nothing back for the budget and caches nothing yet (see "The GitHub proxy") | in review |
| `where [--repo DIR] [--targets FILE]...` | read-only, for the checkout you are in: its top directory, repository and branch; whether a targets file serves it (from this directory, or the same repository from another clone); the plan (the serving cake's `plan.toml`, else `cake/live/pr.toml`, else `cake/slice/pr.toml`); the wip and whether it contains the plan's base; the GitHub account a targets file declares for the repository and that it is not yet used to act, or that none is declared (see "The GitHub account"); then the next command (run it from the top directory) and why. Targets: `--targets`, else `$CAKE_TARGETS`, else `$XDG_STATE_HOME/cake-serve/ui/targets.toml` when it exists. It writes, fetches and sends nothing | built |
| `land` | merge the ready run (landing.md) | built |
| `land --queue FILE`, `land --github-repo o/r --prs N,N [--apply] [--one-at-a-time] [--state D]` | land ordinary pull requests (not slices) in order: each as one commit signed by your own git key, pushed to its branch with a lease, checks waited for, squash-merged; never a bypass (see "Landing ordinary pull requests") | in review |
| `passkeys [status]`, `passkeys grant [--days 1..90] [--all] [--add NAME]... [--drop NAME]...` | which passkeys may approve a landing, and the one Touch ID that grants them for up to 90 days: renews the last grant's passkeys unless told otherwise (landing.md) | in review |
| `stand [--wip W] [--onto REF] [--remote R] [--fetch] [--flatten] [--resolve REF] [--apply]` | move the wip onto its stand: patch-id proof the local copy is stale, a rebase plan with predicted conflicts, `--apply` keeps a backup (see "Moving the wip onto its stand") | built |
| `stand --push --github-repo o/r [--wip W] [--remote R] [--apply]` | push the stood wip: leased on the commit the remote held, kept on a backup; never a trunk, never Empathic (see "Pushing the stood wip") | in review |
| `stand --all --targets T [--github gh] [--apply] [--json]` | stand every wip of a targets file that main left behind, each on its own: a clean, checked flatten, re-iced, pushed through `--push`'s steps; anything else is left as it was and reported; Empathic is stood in the clone and not pushed (see "Standing every wip" for how Empathic is recognised) | in review |
| `sync [--onto REF] [--apply]` | drop what landed from the plan | built |
| `watch --targets T --state D [--land]` | one pass over every wip that moved (landing.md); an entry with `stand = true` is stood first, `serve = false` makes it stand-only | built; standing in review |
| `signed-serve --targets T --state D` | serve one slice, or every slice of one plan, on a Bobby-signed chitin message (landing.md, signing.md); a plan order also pushes the pinned wip first, leased, when the target names its `branch` | built |
| `signed-orders --targets T [--repo o/r] [--slice ID \| --plan-order]` | print the order lines to queue for that signature: one per slice, or with `--plan-order` one per plan after `#` lines listing what it causes (signing.md) | built |
| `toss <slice\|fridge> [--apply]`, `undo` | throw a slice away on purpose (logged in `cake.oplog`); put the last toss back | built |
| `show --foryou`, `show --fridge` | the stale slices, oldest first, with land / fridge / toss; the fridge ("still want this?" after 90 days), each entry, oldest first, with how long it has been held and the reason and state (draft next, needs a decision and whose, keep) of its `fridge` record, tagged `take:<selector>` and `state:draft-next`, `state:keep`, or `state:decide` and `who:<name>`; an entry with none is named | built |
| `new --from-pop <dir>` | draft a plan from a **pop**: a scratch worktree off a base ref (its **stand**) whose `.cake-pop.toml` names `stand` and `stick` (files the pop may not edit; one that did is refused). The key names are cake's own choice, not from a spec | partial |
| `serve pr --test`, `cake mcp`, `cake ui`, hunk selection through jj, `toss` at the jj level | | not built |

**jj or git?** cake's CLI selects hunks by running `git` (`crates/cake-core/src/tree.rs`). `crates/jj-verbs` is a separate library (the only crate that links jj-lib, pinned `=0.46.0`: hunk model and ids ported from jj-hunk, a query language, `Jj::file_changes/select/list/tree_with`) that no cake verb uses yet. There are no jj changes or bookmarks.

## Where a PR's title and body come from

One account (`derived_wants` in `crates/cake/src/main.rs`, over `cake_gh::wants`, which only holds the plan's defaults): `serve pr` **derives** both and ignores the plan's `body`.
- **Prose.** If the slice has `prose`, that is the prose (it is also the body of the commit `bake` makes). Otherwise: the commits in `base..wip` that change only the slice's files (outside the fridge; `wip:` and `HOLD` commits are private and never prose). A squashed wip has no per-slice commit, and the body says so.
- **Title.** The lead commit's subject, else the plan's `title`. With an `outcome` the title is `<n>/<m> <outcome>` and the subject moves to the first line of the body.
- **Body.** It opens with a glance, `> **n/m · outcome · phase**` and the first sentence of `## Why` (phase: planning = draft, pinned, ready), then the stack position and base, the files with their sizes, the `#[test]` functions the slice adds, and the slice's `proves`. See naming.md.

**Gap (not yet true: "the plan is the only owner").** The plan owns title and prose only where it sets `outcome` and `prose`. Without them, `serve pr` reads commit messages from `base..wip` (`crates/cake-core/src/derive.rs`, `rev-list base..wip` then `git log -1` per commit), which assumes a multi-commit wip; with a one-commit wip that touches several slices no commit "changes only this slice's files", so the body says there is no prose. Making the plan the sole owner (no commit reads) is a code change for its own PR.

## Chains

A **chain** is a run of slices each standing on the one before; a slice whose `base` is the trunk starts its own.
- `cake plan` drafts every slice on the trunk (its own chain of one), and chains a slice onto another only where `cake deps` finds that it needs it (`plan::draft`, `chain_by_deps`). One dependency per slice can be expressed; a slice that needs two keeps its base, and `ice` then refuses the plan and names the dependency.
- `serve pr` makes one native Stack per chain of two or more (`cake_gh::wants`, `plan_pr`). A Stack merges bottom-up only, which is why independent directories are separate PRs, not one stack.
- `land` treats every chain as its own queue (landing.md).
- `ice` applies slices cumulatively in order, so a slice based on the trunk is independent as a PR but not in the tree check.

## Baking (`cake bake`)

`cake bake [--apply]` makes the slice branches from the one wip commit: one commit per slice, stacked from the base in plan order, its tree the slice tree `ice` proves (so the top slice plus the fridge is the wip's tree), its message the slice's `title` and `prose` (`plan --from-pr-records` seeds the prose once from each record's `## Why` and `## What changes`). Author and committer are the wip commit's, the dates are the base commit's and nothing is signed, so the same wip and plan give the same commits, and so does a later wip that leaves the slice alone; a branch moves only when its slice or one below it changed (test: `crates/cake-core/tests/bake.rs`, `baking_again_is_the_same_commits_and_a_branch_moves_only_when_its_slice_or_one_below_changed`). A dry run prints new / same / moves per branch; `--apply` points the local branches; nothing is pushed. A slice tree with a root Cargo `[workspace]` gets its own: `members` keeps the crates the slice has, `Cargo.lock` is the wip's pruned by `cargo metadata --offline` (no version moves), and the workspace must load (`cargo metadata --offline --locked`) or the slice is refused. `--gate` runs `[meta] gate` (or `--gate-cmd CMD`) in every slice's tree; every slice is checked and the ones that do not build are listed together. `cake bake` also refuses a tree that adds conflict markers outside Markdown.

## Serving (`cake serve pr`)

- `--dry-run` prints the GitHub requests and sends nothing. Only an iced cake is served.
- `--github gh` uses real GitHub through `gh api`; gh reads its own token at run time. State is read per slice branch (`GET …/pulls?head=owner:branch`, then `GET …/stacks?pull_request=N`). Before sending anything, every slice's branch must be on GitHub (`GET …/branches/{b}`) at the same tree as the local baked branch, else nothing is sent (a commit GitHub rewrote with the same tree is reconciled; signing.md). A GraphQL `errors` reply stops the run.
- `--github http://127.0.0.1:PORT` sends to a local **fakehub** (`cargo build -p cake-gh --features fake --bin fakehub`; binds loopback only, no token, no TLS). It implements the PR, Stack, check-run, review, branch-rule and merge-async routes, `GET /user`, and the two GraphQL draft/ready mutations.
- `--update [--open pulls.json] [--stacks stacks.json] [--remote R]` serves onto what is already open: a slice whose branch has an open PR keeps it and gets a `PATCH` for each of base, title, body that differs (an app's footer on the body is kept); a missing one is created; the Stack is kept, extended with `add`, or unstacked and made again. Every difference is named (also an open PR on a slice's branch no slice serves). `--remote R` compares each slice's tree with `R/<branch>`.
- PR state lives in the plan: `draft`, `assignees`, `reviewers`, `labels` per slice (absent = not managed). Serving makes GitHub match (REST for assignees, reviewers, labels; GraphQL `markPullRequestReadyForReview` / `convertPullRequestToDraft` for draft, the one thing REST cannot set).
- `[fridge] never = [...]` is what no slice may serve; `plan --from-pr-records` writes `pr/**`, `.qual`, `**/.qual`, `CLAUDE.md~qualifier` (or `--never SEL`). (`.qual` files are records of the separate `qualifier` review tool; qualifier.md describes how a slice proves records. It says itself it is a convention no code enforces.)

## The GitHub account

A targets file can declare a GitHub account for a repository, with `gh_user` on the repository's `[[wip]]` entry (`crates/cake/src/account.rs`):

```toml
[[wip]]
repo = "acme/lamp"
clone = "/srv/acme/lamp"
branch = "wip/dana"
dir = "/srv/acme/lamp-cake"
gh_user = "lamp-bot"       # the account declared for acme/lamp
```

**Declared only, not yet used to act.** `cake where` shows the declared account. No push or GitHub call of cake's is made as it yet: `cake watch`, `cake stand` and the rest still run as gh's own login and the shell's git credentials. Wiring the account in is a later change.

Which key means what:
- `[[wip]] gh_user`: the account declared for that one repository (above).
- `[[bakehouse]] gh_user`: the login whose token reads that owner's shop (`cake shop --targets`, see `crates/cake/src/bakehouses.rs`). The wip branch and the PR author stay the active login's. It declares no account for the owner's repositories.

The targets files are every `--targets FILE`, else `$CAKE_TARGETS`, else `$XDG_STATE_HOME/cake-serve/ui/targets.toml` when it exists; the first file that declares an account for the repository wins. Repository and account names are compared without regard to case, as GitHub compares them. A declaration that cannot be used is an error, never a fall back to the shell's account: an empty `gh_user` or one that is not a GitHub login, a `gh_user` on a `[[wip]]` whose `repo` is not `owner/name`, or two different accounts in one file for the same repository. `cake where` names the declared account, what declared it, and that it is not yet used to act, or says none is declared (gh's own login decides). Declaring an account reads no token.

## Reading GitHub (`cake fetch`, `cake status`)

`cake budget [--for background|key-run] [--pool rest|graphql] [--github gh] [--json]` says what is left of GitHub's hourly limits before anything is read: one line per pool (`rest`, `graphql`), result first, with when the pool resets. Reading it costs none of the hourly limits (`GET /rate_limit` is outside them), but GitHub may count it toward its secondary limits, so read it once per pass, not in a tight loop. One account's 5,000 REST requests and 5,000 GraphQL points an hour are shared by everything that uses it, so the last 1,500 of each pool (or half its limit, if that is less) are kept for runs under the owner's key (a landing, a signed serve): for a background caller, the default, a pool at or under that says `wait:`; for `--for key-run` a pool says `wait:` only when it is empty. `--pool rest` or `--pool graphql` asks only about the pool a caller spends, so a REST reader is not held back by GraphQL. The exit is 0 to go, 1 to wait, and 2 when the limits could not be read (no gh, a bad login), so a caller that sleeps on 1 never loops on 2. As built this is the rule and the command only: no other cake verb waits on it yet, and nothing stops a tool that calls `gh` by itself. In a script: `cake budget --pool rest || exit`.

cake is the one reader of GitHub in the workflow; both verbs go through cake-gh (`--github gh`, the default, or a fakehub), GET only, and only for the plan's slice branches. Lists are read 100 a page until a short page.
- `cake fetch --github-repo o/r [--out pulls.json] [--stacks stacks.json]` writes the open PRs of the plan's slices (and the stacks they are in) as the raw `GET …/pulls?state=open` / `…/stacks` arrays that `ice --check --open` and `serve pr --update --open` read (pulls to stdout without `--out`). Files are written by temp file and rename.
- `cake status --github-repo o/r [--json]` says per slice: PR number, state, draft, `mergeable` and `mergeable_state`, every check of the head commit with its conclusion (marked `required` when the branch's rules require it; a required check that has not run is `missing`), and the review decision (APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, NONE; derived from the reviews and requested reviewers).
- `cake shop [--owner empathic] [--branch wip/<gh user>] [--json] [--html FILE] [--out FILE]` is not about the plan: for every non-archived repo of the owner that has the branch it says where the branch stands against the repo's default branch (`compare/{default}...{branch}`: ahead, behind, status ahead/behind/diverged/identical), the branch tip's commit date, your open PRs there (ready, draft; and in the JSON each one as `pulls`: number, title, draft and `head_ref`, its branch, from the same read), and — read from the one repo listing already fetched, no extra call per repo — its visibility, description, language and when it was last pushed. Two more reads per repo: `plan_slices`, the number of `[[slice]]` tables in `cake/live/pr.toml` at the branch (the contents API; `null` when the branch has no such file), and `other_wips`, the names of the repo's other branches starting with `wip/` (the branches list; at most 20 names, with `other_wips_more` true when there are more). The JSON also holds `no_wip`: every repo of the owner without the branch where you have an open PR, each with its `pulls` (at least one more read, the open PRs, paged, for each repo without the branch; a repo that answers 404 is skipped). And `eaten`: your pull requests in the owner's repos merged in the last 7 days (repo, number, title and the day merged; one issue search for the whole owner, at most 100 named, with `eaten_more` true when there are more or the search stopped early; when the search fails the snapshot is still written, with `eaten_error` saying why and no `eaten`). And `loose`: per repo, your branches that are ahead of the default branch and never had a pull request (not the branch itself, the default branch, another `wip/` branch or cake's own `backup/` and `stand/` branches; the tip commit written or committed by you, and over a day old, so a branch just pushed is not raised before its pull request can be opened): each one from the last 30 days by name with `ahead_by` and the day of its tip, latest first, older ones only counted (`older`), and `more` true when the repo has over 100 branches, of which one page is read. One GraphQL read for each repo pushed to in the last 30 days; when a read fails (a repo that has gone since it was listed fails it too) the snapshot is still written, with `loose_error` saying why and no `loose`. And `counter`: per repo, the numbers of your pull requests that wait only on your key (ready for review, on the default branch, no conflict with it, no review asked for or asking for changes, every check that reported on the head commit passed, the default branch's rulesets require signed commits, and at least one commit has no valid signature), with `more` true when the repo has over 100 open pull requests; one GraphQL read for each repo where a pull request of yours is ready, and a failure (a repo that has gone is one) leaves `counter_error` and no `counter`. It cannot see classic branch protection, a required check that never reported, or a stack: every pull request of a stack targets the default branch, so a child is counted while its parent is open. `--html` writes one self-contained page (a `<table>` with a caption and header cells, no script, no external asset). `--out FILE` writes the same data as JSON (`{"owner","branch","repos","no_wip","eaten","loose","counter"}`); put it at `<targets dir>/shop-<owner>.json` and `cake serve ui`'s shop window reads it (a cron or `cake watch`-style job runs `cake shop --out`, never the UI itself — it makes no GitHub calls). Reads only, through `gh`: GET requests, and GraphQL queries for `loose` and `counter`.

## The GitHub proxy (`cake hub proxy`)

`cake hub proxy [--socket PATH] [--listen 127.0.0.1:PORT] [--upstream URL] [--upstream-timeout SECS] [--log FILE]` is one network proxy in front of api.github.com, so every call can be counted, whoever makes it. As built it logs and passes through: beyond the guards below it refuses nothing and caches nothing. Keeping the reserve for key runs (`cake budget`'s rule) and answering repeat reads from a cache are later layers.

- **Where callers reach it.** A unix socket at PATH (default `$XDG_STATE_HOME/cake-hub/github.sock`, else `~/.local/state/cake-hub/github.sock`). gh uses it when its config sets `http_unix_socket` to that path: over the socket gh speaks plain HTTP/1.1, with the request's own Host (`api.github.com`) and its own `Authorization`. Anything that takes an API base URL can use `--listen` instead, a loopback address only (`http://127.0.0.1:PORT`). Nothing changes for a caller until its config points at the hub.
- **Who may call.** The hub's directory (the socket's, the log's and the key's) is made 0700 if missing; one that is there and open to group or others, or another user's, is refused, and the hub does not start. The socket is 0600, and a peer whose uid (from `getpeereid` on macOS, `SO_PEERCRED` on Linux) is not this user's is hung up on. A TCP caller must send the hub's key in `X-Cake-Hub-Key`: 64 hex digits written to `hub.key` beside the socket (0600, new at each start, so read it again after a restart), compared in constant time and never forwarded. On TCP the Host must be `localhost`, `127.0.0.1`, `[::1]` or `github.localhost`, with any port (another name is DNS rebinding: 421); without the key, or with another, the answer is 403. A request that carries `Origin` or `Sec-Fetch-Site` was sent by a browser and is refused (403) on either listener.
- **Who.** On the socket, the caller is the connecting process: its pid (`LOCAL_PEEREPID` on macOS, `SO_PEERCRED` on Linux) and its process name. On TCP, the caller names itself with an `X-Cake-Caller` header; without one it is its address. The header is dropped before the call goes on. The User-Agent is kept and logged (gh's says `Agent/claude-code_…` when an agent is calling).
- **Forward.** Each call goes by its Host: `api.github.com` (and on TCP this machine's own names) to URL (default `https://api.github.com`; tests point it at a plain-http fake), `uploads.github.com` to `https://uploads.github.com` (with `--upstream`, to URL too); any other Host is refused with 421 and never sent. That includes `github.com` and the hosts GitHub redirects downloads to (codeload, objects.githubusercontent.com), so a gh command that needs those (signing in, `gh release download`, `gh run download`) fails through the hub. That gh sends every host over `http_unix_socket` is read from gh's go-gh library (gh 2.98.0 links its `newUnixDomainSocketRoundTripper`), not checked against its source. CONNECT is refused with 405, and a target that is not a path (`*`, `http://host/…`) with 400. The call goes under the hub's own token, read once at start from `GH_TOKEN`, else `gh auth token`. The caller's `Authorization` and `Proxy-Authorization` are dropped, every copy, so a caller needs no token. Bodies stream both ways. SECS (default 120) is how long an exchange with the upstream may stay quiet, not a deadline: an answer head that has not come SECS after the request's last byte went is answered 504 (the wait starts again with each piece of the request body, so a long `gh release upload` that keeps moving is never cut off), and an answer body that sends nothing more for SECS is cut off (the caller sees it end short); a caller that takes more than 30 seconds to send a request head is hung up on. The token is never printed or logged.
- **Spend.** One JSON line per call is appended to FILE (default `spend.jsonl` beside the socket; 0600, and an older one is tightened to 0600): `ts`, `caller`, `pid`, `process`, `peer`, `agent`, `method`, `path` (never the query string), `op` (the GraphQL operation's name, for a `POST …/graphql` of at most 64 KiB that names one), `status`, `from` (`upstream`, or `hub` for an answer the hub made itself: a refusal, a body it could not read, a 502 when the upstream cannot be reached, a 504), and GitHub's `x-ratelimit-*` headers as `resource`, `limit`, `remaining`, `used`, `reset`, with `ms`. A TCP request refused before it was let in (no key, another key, a Host off the list, a browser) is different: the caller is its address only (its `X-Cake-Caller` and User-Agent are not read), it is in no total, and such refusals get at most one line a minute, whose `refused` says how many there were since the previous such line, its own included; so a process without the key can neither fill the log nor write into the totals. `GET /_cake/spend` on either listener (on TCP with the key) is answered by the hub and never forwarded: the last hour's calls per caller (and per resource within each caller), and per resource the calls and the last `limit`, `remaining`, `used` and `reset` seen. The totals are kept in memory, so they start again when the hub does; the log keeps everything.

The handling is a Tower stack, `Who → Spend → Forward`, in `crates/cake-gh/src/hub` (feature `hub`), over `http` requests and responses with no cake type in the layer signatures, so the same layers can mount in another Tower proxy.

## Dependencies between slices (`cake deps`)

`cake deps` lists what a slice needs from a later owner, read lexically from the Rust hunks:
- a name it uses that only a later slice defines (an item new to the wip, in the same crate's `src/`);
- a `pub` field it adds whose initializers, inside existing `S { … }` literals, sit in later slices or the fridge.

Each dependency comes with the `cake move` that fixes it. `cake ice` refuses a plan that has any (so `ice --check` and `serve` do too). The check is Rust-only (Cargo workspaces).

`cake deps` finds what a slice's own content needs from a later slice's content. It does not find what a slice's own CI run needs from a later slice's CI configuration (a tool only installed by a workflow file that lands later), or what a tool outside the test suite reads from the pushed tree (a secret scanner's allowlist). `cake fix` (below) covers those.

## Placing hunks dynamically (`cake fix`)

Moving a hunk by hand, after CI fails on it, does not scale past a few slices. `cake fix` runs each slice's own `[meta] check` (or its own `check`) against that slice's own extracted tree, in plan order, and on the first failure looks for the `cake move` that fixes it — then re-checks, stopping once every slice passes or it cannot find one.

```
$ cake fix --plan cake/slice/pr.toml --lock cake.lock
ok   pr/core
FAIL pr/cli
cake move crates/cli/tests/needs_qualifier.rs#3f2a1c9d0b7e pr/118-ci
  # crates/cli/tests/needs_qualifier.rs#3f2a1c9d0b7e needs `qualifier`, which only pr/118-ci's own hunk provides ([meta] check_provides)

dry run: add --apply to move these hunks and re-ice
```

- **Caching.** Each slice's check is cached by its own tree (and its parent's, since a check can read the commit's diff), so a re-run after an unrelated move only re-checks the slices whose tree actually changed. Default cache directory: `<git-common-dir>/cake/checks`; `--cache-dir` moves it, `--no-cache` turns it off. Only a PASS is cached — a FAIL always runs again, so a transient or environment-dependent failure (a tool missing on this machine, a flaky test) never sticks around poisoning a later, better-informed run. The key does not cover anything outside the slice's own extracted tree: a check command that reads the repo's own working-tree checkout (`gitleaks git "$CAKE_REPO"` without an explicit `--config`, say, which auto-discovers a config file from wherever the repo's `HEAD` happens to be checked out) can give a stale answer across repo states the key never saw change. Write such a check so it only reads what `CAKE_REPO`/`CAKE_COMMIT`/`CAKE_PARENT` name explicitly.
- **Timeout.** Each check gets `--check-timeout SECS` (default 600): past it, the whole process group the check started (not just its immediate shell) is killed and the run counts as a failure, with the last lines of its output and a note that it timed out. A check's output is always capped to its last 40 lines in any report.
- **One build cache.** Unless the environment already sets `CARGO_TARGET_DIR`, every check shares one — `<git-common-dir>/cake/target` — across every slice and round, so a cargo-based check is not a cold build every time.
- **Candidates, cheapest first:** a `[meta] check_reads` path the slice's chain lacks (moved back into it); a `[meta] check_provides` tool the slice's own hunk names (moved forward to the owner that provides it); a literal path or directory a slice's own `.rs` file names, owned outside its chain (moved to whichever owner holds the most of it); failing those, a bounded try of each of the slice's own hunks moved to the next slice.
- **Verified, never guessed.** Every candidate is applied to a scratch copy of the plan, re-iced (so a move that breaks `cake deps` is refused the same way `cake ice` would refuse it), re-baked and re-checked before it is reported — including every destination's own check, which always runs whether or not `--only` named it: `--only` narrows which slice `fix` is searching a fix FOR, never which destination a verified move is allowed to leave unchecked. A slice can fail for more than one reason at once; `fix` then tries the matching candidates together, dropping any that turn out not to be needed.
- **Whole hunks only.** A candidate names a hunk (`path#id`), and a `cake move` changes only `take`. A candidate whose hunk is split between owners (each holding some of its changed lines), or whose lines its owner holds through `selects`, is skipped, never tried: a stuck run lists it as `skipped:`, naming who holds which lines, for a person to move the lines with line selectors (`cake move path:+N-M <slice>`) or to change the selector. A skip costs no check run. `fix` never proposes a line move.
- **`--apply`** writes the moves to the plan and re-ices (stamping `cake.lock` as `cake ice` would) only when the run is actually `fixed`; a stuck or partial run (including one where nothing had a check to run at all) writes nothing — never a half-moved plan left for someone to notice and undo by hand. Without `--apply`, `fix` only prints the `cake move` lines. **`--only SLICE`** (repeatable) restricts which slices' checks run at all, for a targeted re-check on a large plan; an id the plan does not have is refused up front. `fix` never moves a hunk into, or out of, the fridge. The process exits non-zero whenever it is not `fixed` — stuck on a slice, out of `--max-rounds`, or nothing to check — so a caller can tell from the exit code alone, never by parsing stdout for "every slice's check passes".

## After a landing (`cake sync`)

`cake sync [--onto REF] [--apply]` says which slices REF (default: the plan's base) now has. The match is by content, not by order or PR: for every path a slice changes in cake.lock, REF holds what that slice, or one above it, left there (a root `Cargo.toml`/`Cargo.lock` also matches the workspace `cake bake` derived). The plan shrinks only once the author has rebased the wip onto REF; only `cake stand --apply` rewrites the wip, by hand, with a backup. Then `--apply` drops the landed slices and their pins, re-points a slice that stood on a landed one, keeps each remaining slice's branch name (the new numbering must not rename an open PR's branch), sets `[meta] base` to REF and re-ices.

## Moving the wip onto its stand (`cake stand`)

The **stand** is the branch the cake sits on (`[meta] base`, default the remote's default branch). `cake sync` waits for the author to rebase the wip onto it and does not rewrite the wip itself; `cake stand` is the verb that does that rebase, run by hand or by `cake stand --all` (never by `sync`; see "Standing every wip"). It is the one place cake rewrites the wip, and it keeps the wip a **series of commits** (a rebase, not a squash): `bake` and `ice` read the wip's tree, so new commit ids change nothing for them, and the plan is re-iced afterwards.

`cake stand [--repo R] [--wip W] [--onto REF] [--remote origin] [--fetch] [--apply] [--json]` (`--wip` default: the branch checked out; `--onto` default: the plan's `[meta] base` at the remote, else the remote's default branch; `--fetch` runs `git fetch <remote>` first, since the proof is only as fresh as the remote-tracking refs). A dry run by default; it reports:

- the remote and local wip tips, and ahead/behind of each against the stand;
- a **proof** for every commit on the local wip and not on the remote wip or the stand: (a) patch-equal (`git patch-id --verbatim`) to a commit on the remote wip or the stand, (b) same subject and touched paths but a different patch (named; not proof), (c) UNMATCHED (exists nowhere remote; a merge commit has no patch-id and is unmatched);
- uncommitted changes (tracked and untracked, in the checkout and in the worktree that holds the wip), and other local branches and worktrees holding commits reachable from no remote ref (count and tip; informational);
- the plan: the wip commits the stand already has by patch-id (dropped), the commits replayed, and the rebase itself run in a temporary detached worktree (the checkout is never touched), any conflict named. The result's tree must equal `git merge-tree --write-tree <old wip> <stand>`; if it does not, that is a refusal, and it names the files the two differ in (a merge driver in `.gitattributes`, such as `merge=union`, can keep in the merge what a later commit removed, which the replay does not). When that merge is clean, it is done again the way GitHub merges, with no merge driver from `.gitattributes` (`git --attr-source=<empty tree> -c core.attributesFile=/dev/null -c merge.default=text merge-tree`, the system attributes off and the merge settings at git's defaults, git 2.40 or later; a merge attribute in `$GIT_DIR/info/attributes`, which git always reads, is an error). A file that conflicts there is reported, not refused: "GitHub calls the branch as it is now conflicting in <files>", since a conflicting pull request runs no `pull_request` workflow, and standing the branch puts the stand in it, which clears that (`rebase.github_conflicts` in `--json`; test: `a_conflict_only_github_sees_is_named_and_apply_changes_nothing`). Where both sides changed a `merge=union` file, the replay and the merge keep the two sides in a different order, so the tree check refuses: such a branch is stood by a merge (`cake stand --merge`, below), not a replay. `--flatten` does not make this check yet.

The rebase **source** is the local wip when it contains the remote wip (unpushed commits are carried, so none can be lost), else the remote wip (the local copy is a stale one and is replaced, so every local-only commit must be patch-equal or `--apply` refuses). The dry run exits nonzero unless every local-only commit is patch-equal and there is nothing uncommitted, no predicted conflict and no tree mismatch.

`--apply` refuses, changing nothing, and names each reason; otherwise it creates `backup/wip-<UTC date-time>` at the old local tip, points the wip at the result, leaves the checkout on it, and prints what it did **not** do: the push (`git push --force-with-lease=<wip>:<old remote tip> <remote> <wip>`) and `cake sync --onto <REF> --apply` / re-ice. It never pushes and never deletes. Run again, it finds nothing to do.

### Standing a pull request's branch by a merge (`cake stand --merge`)

A rebase writes every commit again, so a branch of signed commits comes out unsigned. Any branch that is not `wip/*` is therefore stood by a merge, by default (`--merge` asks for it on any branch, `--rebase` for the replay; `--flatten`, `--from`, `--resolve` and `--restack` are the replay's and are refused with `--merge`). The new tip is one merge commit whose parents are the branch's tip and the stand: every commit of the branch, signature and all, is kept as it is, and the new tip is a fast-forward of the old one.

The merge is the one GitHub will see: no merge driver from `.gitattributes`. Each file that conflicts there and that both sides declare `merge=union` is resolved by keeping both sides' records: the stand's lines, less any the branch deleted, then the lines the branch added, in its order (a line either side deleted stays deleted). Any other conflict, a resolution that would keep a conflict marker line, or a branch with no single merge base is refused: a person resolves it. So is a local branch whose remote copy has commits it lacks (the merge would be refused when sent). The result is checked to differ from GitHub's merge only in the resolved files; the stand is its second parent, so GitHub's merge of the two is its own tree. `--apply` refuses a branch in the middle of a rebase in any worktree or checked out in more than one, and never overwrites an ignored file (`--no-overwrite-ignore`). The merge commit is cake's, dated `--now`, and unsigned.

The dry run prints the tree and commit (written as objects, no ref moved). `--apply` moves only the local branch, only from the tip it read: a branch checked out in a worktree fast-forwards there (`git merge --ff-only`), one checked out nowhere moves by `git update-ref` with the old tip as the expected value. It sends nothing and deletes nothing. `--json` gives `branch`, `tip`, `stand`, `stand_tip`, `state` (`merge`, `already on the stand`, `refused`), `kept`, `github_conflicts`, `resolved`, `tree`, `commit`, `refusals`, `applied`. Tests: `a_pull_request_branch_is_stood_by_a_merge_that_keeps_its_commits`, `a_pull_request_branch_with_a_real_conflict_is_refused_and_left_alone`.

### Pushing the stood wip (`cake stand --push`)

`cake stand --push --github-repo o/r [--repo R] [--wip W] [--remote origin] [--github gh] [--apply] [--json]` is the push `--apply` printed, done by cake. It runs no stand: it pushes the local wip as it is, and is refused with `--onto`, `--fetch`, `--flatten`, `--from`, `--resolve` or `--restack`. A dry run by default; with `--apply` it sends one push. Before anything is sent it checks, and refuses on the first that fails, sending nothing:

- the branch is a wip (`wip/*`; default the branch checked out);
- the remote has exactly one push URL, and it is the URL the remote is read from (no `pushurl` elsewhere, no second one): the checks below read the remote there, so the push goes nowhere else;
- the repository is not Empathic: neither `--github-repo` nor the remote's URL names an `empathic` owner. Nothing in an Empathic repository is pushed without Bobby's signature, and this step has none: queue the signed order (signing.md). A URL on GitHub must name the `--github-repo` repository, and one that mentions GitHub but names no repository is refused;
- GitHub answers `--github-repo` with that same repository: its `full_name` (read with the default branch) must equal `--github-repo`, case aside, and must not be an Empathic one. GitHub follows a renamed or transferred repository's old name, so this is what catches a repository that has moved;
- the remote has the wip as the clone last fetched it (`refs/remotes/<remote>/<wip>`). A wip the remote does not have is refused: the first push of a wip is its owner's own;
- the remote still holds that commit, read again with `git ls-remote`. Anything else means it moved: fetch, stand again, then push. If it already holds the local wip, there is nothing to push;
- that commit is kept on a `backup/wip-*` branch (`stand --apply` makes one), so the push leaves it somewhere;
- the branch is not a trunk: GitHub's default branch for `--github-repo` (read now; unread, nothing is sent), the remote's recorded default, and main, master and trunk.

The push is `git -c core.fsmonitor=false push -q --force-with-lease=refs/heads/<wip>:<that commit> --no-recurse-submodules --no-follow-tags -- <remote> <local commit>:refs/heads/<wip>`, with full commit ids on both sides (`cake_core::trunk::wip_push_args`; `push_args` itself refuses a `wip/*` branch without a full commit id as its lease, and gives every cake push the two `--no-*` flags, so no submodule or tag goes with it whatever the config says). The lease holds the same rule at the moment git sends, so a push made after the check is refused by git, not overwritten. When git reports an error, cake reads the remote before calling it a refusal, because git can fail after the remote took the push (a dropped connection): a remote that holds the pushed commit means the push was made (`pushed`, with a `warning:` line carrying what git said); a remote that holds anything else (the commit it had, or another pusher's) means it was refused, and cake prints what git said and nothing more: it does not guess why; a remote that cannot be read is reported as not known, and the audit line's result is `unconfirmed: ...`, never `refused` or `pushed`. Afterwards the remote is read back. Once git has accepted the push it was made, so the state is `pushed` whatever the read-back finds: when the read-back fails or finds another commit, the outcome carries a `warning:` line saying so (`readback_warning` in `--json`), never a refusal. Nothing is deleted.

### Standing every wip (`cake stand --all`)

`cake stand --all --targets T [--github gh] [--apply] [--json]` takes every `[[wip]]` of a targets file (the one `cake watch` reads) and stands each on its own; one target's failure does not stop the next. It is refused with `--push`, `--onto`, `--wip`, `--fetch`, `--flatten`, `--from`, `--resolve` or `--restack`: each target's stand, remote and push come from its own clone and plan. A dry run by default. For each target, in its clone:

Each target holds a lock in its clone's git directory for the whole target: an exclusive `flock` on `cake-stand.lock`, which the kernel drops when the holder exits, however it exits. A second run, or `cake watch` standing the same clone, finds it held and leaves that wip `left-untouched`, with `transient: "lock"`. The file is never removed; while held it names the holder's pid for a person reading it, and the pid in it is not the lock (a file nobody holds is free, whatever it says). Before its fetch, the stand asks origin which of the wip and the stand it has (`git ls-remote`). Origin that cannot be read at all, or a fetch that fails after it answered, leaves the wip `left-untouched` with `transient: "fetch"`. A branch origin does not have (a wip never pushed, or deleted there) is a real failure, with no `transient`. A `transient` outcome is not counted as needing its owner; `cake stand --all` still exits 1 for `fetch`, since it keeps no count of passes, and not for `lock`. In `cake watch`, a skipped stand is named in the pass's detail as skipped and tried again next pass, and the target's record is not replaced: the last real record stays, so an earlier failure stays on the attention page, with only `skips` (passes skipped in a row) and `last_skip` (the reason) updated. With no earlier record, the skip is written with its `transient`, and the page keeps the snapshot's own rule for the "behind" item. The third skip in a row is no longer transient: it is recorded as `left-untouched`, the reason says how many passes were skipped, and it needs its owner like any stand that did not finish.

1. one fetch of exactly two branches, by explicit refspecs into `refs/remotes/origin/*` (the clone's own fetch refspec is not relied on): the stand, `origin/<trunk>` (the plan's `[meta] trunk`, else origin's default branch), and origin's wip. The commit of origin's wip read now is the lease of the push in step 5. A dry run fetches too: it writes objects and those two remote-tracking refs, and the push's dry run reads GitHub;
2. origin's wip already has the stand: `not-behind`, nothing is done. A local wip with commits that are neither on origin's wip nor on the stand is `left-untouched`: the flatten would carry them and the push would publish them, and that is its owner's call. The one exception is a local tip that is cake's own recorded flatten (`refs/cake/flat/*`) of what origin's wip holds, the stand of an earlier run whose push did not happen;
3. otherwise the stand `cake stand --onto origin/<trunk> --flatten --apply` makes, with the same tree check and the same `backup/wip-*` branches. It goes ahead only when that stand is clean and checked. A predicted conflict (no side ref is written: cake resolves nothing here; the line names the command that does), a failed or missing tree check, uncommitted changes, a side ref with decisions waiting, or any other refusal leaves the wip exactly as it was: `left-untouched`, with the reason. If the stand fails after it moved the wip, the wip is put back only when it is still the commit the stand was making; if the wip is anything else by then (a commit made after the report, which the stand's compare-and-swap would not overwrite), another hand moved it, and it is left as it is, `left-untouched`, with a reason that says it moved. When the stand's commit is there with another hand's commit on top, the stand did move the wip: `stand-failed`, NOT undone (that would drop their commit), and the reason says so. If the wip is the stand's commit and cannot be put back, the state is `stand-failed`;
4. the re-ice: `cake sync --apply --onto origin/<trunk>` (when the target has a `cake.lock`), then `cake ice`, on the target's own plan files. If it fails, the plan files are put back, and the wip too when it is still the commit the stand made and its checkout goes back with `git reset --keep` (which refuses rather than drop an edit): `reice-failed`, and the reason says "the stand was undone" or "the stand was NOT undone" and why. The backups stay;
5. the push, only through `cake stand --push`'s steps above, leased on the commit step 1 read, and sending only the commit step 3 stood (or found stood): a local wip or an origin wip that is anything else by then is refused with nothing sent. `stood-and-pushed`, or `stood-push-refused` with what git or the check said (origin is left as it was). An Empathic repository is not pushed: it is stood and re-iced in the clone, and the line says the push waits for the owner's signed order (`stood-push-waits-signature`). No flag or option of this command changes that. What makes a repository Empathic is its name, the remote's URL, and GitHub's answer for the repository (a repository transferred into empathic under an old name is caught only by that answer, read through `--github` or `CAKE_GH`, so the push is only as safe as the GitHub those name).

`cake watch` runs the same stand at the start of each pass for an entry with `stand = true` (landing.md, "Standing in each pass").

A wip stood in an earlier run whose push did not happen is not stood again: the next run finds nothing to stand and tries the push again (an Empathic one keeps waiting). So a second run after a successful one is a no-op.

Limits, as built: the re-ice runs before the push, so a refused push leaves the plan files iced against a wip only the clone has (re-icing after the push is a larger change, not made here). A stand whose re-ice of a plan.toml finished in a `cake watch` pass is recorded as `refs/cake/stood/<wip>` in the clone; `cake stand --all`, and an entry with no plan.toml, record nothing (one ref per wip, overwritten; only `cake watch`'s `unattended_wip_push` reads it). Nothing prunes the `backup/wip-*` branches or `refs/cake/flat/*`: they grow with every stand, and after the push the backup in the clone is the only copy of the history origin had; the line counts the backup branches in the clone. The stand itself moves a checkout of the wip with `cake stand --apply`'s `git reset --hard` (cake-core `stand.rs`); the report has already refused any uncommitted path the result would overwrite, but that reset runs unattended here (`--keep` there is not the same one-word change: the branch is moved before the reset).

The output is one line per target; `--json` gives an array of `{repo, branch, state, stand, behind, from, to, backups, backups_in_clone, reason, at, unsigned}`, plus `transient` (`lock` or `fetch`) on a `left-untouched` that only skipped the wip, and in a `cake watch` record `skips` (`at`: the stand's time in Unix seconds; `unsigned`: true only for a `cake watch` push under `unattended_wip_push`, never here). The exit is 0 when every target is `not-behind`, `stood-and-pushed`, `stood-push-waits-signature`, or a dry run (`would-stand`, `would-send`), and 1 when any is `left-untouched`, `reice-failed`, `stand-failed` or `stood-push-refused`. An unattended job runs `cake stand --all --targets T --apply --json`. The push uses whatever git credentials the clone has; cake adds none, and does not bypass a pre-push hook.

### `--flatten`: the derived series of changes is what matters

`cake bake` and `cake ice` read the wip's tree and derive the series of changes (the slices) from it, so the wip's own commit history is not something cake needs to preserve. `cake stand --flatten [--from local|remote] [--resolve SIDE_REF] [--apply]` makes the new wip the stand plus **one** commit:

- its tree is the three-way merge of the wip and the stand (`git merge-tree --write-tree`, base = their merge-base). Conflicts can only come from what the stand gained since the wip last merged it, and any hand-made resolution in the wip's own "merge main into wip" commits is already in the tree that is merged, so it survives (a linear rebase replays those commits and throws the resolutions away);
- **both wips are carried, in two stages so paths stay tracked.** When the local and remote wips have diverged, cake first merges the two wips alone. If they disagree on files, **stage 1** is those decisions (kind `wip-vs-wip`, claims `local|remote|merged|deleted`); the side ref holds only their merge, the report says "STAGE 1 of 2", and a moving stand does not disturb it. The same `--resolve` run then merges the decided result with the stand (**stage 2**): the stand's renames, deletions and edits are applied by git's rename detection, and its conflicts are ordinary wip-vs-stand decisions listed at their result paths (the stage-1 side ref is kept as `<side>-stage1`). The decided merge is recorded under `refs/cake/merged/<side>`. A wip that is a flatten the other went into (recorded by cake under `refs/cake/flat/`, not by a trailer) already carries it. `--from` only labels which side you prefer in a wip-vs-wip decision; it chooses nothing, is refused with an unknown value, and is refused without `--flatten`;
- the commit message lists the old tip, the stand, how many commits it folds and their subjects (at most 40); author, committer and dates are the old tip's, as `bake` does for slice commits. `--apply` keeps **both** old tips: `backup/wip-<UTC>` at the local wip and `backup/wip-<UTC>-remote` at the fetched remote wip (the force-with-lease push it prints overwrites the remote);
- a clean merge: `--apply` moves the wip (refusals as for a rebase: uncommitted, mid-rebase, ignored files or directories the reset would overwrite, compare-and-swap on the old tip) and prints the push it did not do. Run again, it is a no-op, also after a resolve and before the push;
- a conflict: `--apply` writes the conflicted result (markers in the files) to **the one side ref of this wip**, `stand/<wip with / as ->` (for `wip/bob`: `stand/wip-bob`), records the exact commit under `refs/cake/stand/...`, and changes nothing else. It reuses the ref when nothing changed, replaces it when it is still untouched, and refuses when it already holds resolution work on an older merge. The side ref is listed under its own heading, not under "other local work". The output is the **decision list**: each conflicted file with its kind (`content`, `binary`, `symlink`, `gitlink`, `modify/delete`, `add/add`, `wip-vs-wip`), the blob on the base, the wip and the stand, and the exact `Cake-Resolved` line to use; the exit is nonzero;
- `--resolve`: a person or agent resolves the files on the side ref and **commits on top of the commit cake wrote**, with one trailer per conflicted file in the message: `Cake-Resolved: <path> = wip|stand|merged|deleted` (`local|remote` for `wip-vs-wip`; no `merged` for a gitlink or symlink). `cake stand --flatten --resolve stand/wip-bob --apply` then requires: the side ref descends, by first parent, from the exact commit cake wrote; it was made from this very wip and stand; every conflicted file has a claim and the tree backs it (`wip`/`stand` equal that blob, `deleted` is absent, `merged` differs from both sides and from the unresolved file and has no `<<<<<<< `, `=======` or `>>>>>>> ` lines); and every other path equals the recomputed merge tree. An untouched side ref, a missing claim, an amended or hand-made commit are refused, naming the undecided paths. Then it makes the one commit from the resolved tree and moves the wip like a clean flatten. Nothing is deleted.
- a plan that cuts slices by commit (`commit =` in a slice) refuses `--flatten`, naming the plan line: flattening would rewrite the commits those slices are cut from.

The invariant stated and checked is: the new wip's tree equals the merge tree (or, after `--resolve`, equals it outside the conflicted files, each of which was decided and verified). The derived series of changes is therefore unchanged apart from what the stand now contains; `cake sync --onto REF` in dry-run shows which slices that is. The history shape afterwards is one commit on the stand, with no merge commits.

**Backstop.** Whatever the route, a result that adds conflict markers the stand does not have (`tree::conflict_markers`) is refused before the wip moves, clean apply and resolve alike. A `deleted` claim must be one of the conflict's own sides, or the file must have been in the unresolved tree. `--apply` reuses a `backup/wip-*` branch that already points at the old tip instead of adding a second one, and `--resolve --restack` with nothing moved changes nothing.

Exit status: 0 when nothing needs a human; 1 otherwise (UNMATCHED or uncommitted work, a refusal, decisions remaining). Scripts should read `--json`, which stays on stdout: `refusals`, `side_ref`, `live_side_ref`, `error`, `clean`, `mode`.

## Landing ordinary pull requests (`cake land --queue`, `cake land --prs`)

    cake land --queue <file.toml> [--apply] [--one-at-a-time] [--json] [--state <dir>] [--heads-from <file>]... [--at N@<head>,...] [--github gh]
    cake land --github-repo <owner/name> --prs 218,219@<head>,217 [--apply] [--one-at-a-time] [--json] [--state <dir>] [--heads-from <file>]... [--at N@<head>,...] [--github gh]

This lands pull requests that are **not** slices of a plan, in the order given, in a repository on github.com whose default branch requires signed commits and squash merges. As built it needs two more things of that repository: the required checks must come from **rulesets** (classic branch protection does not show in `GET …/rules/branches/{branch}`, and the command stops with "name no required check"), and each required check must be a **check run** (a required legacy commit status never appears among the check runs, and the wait ends after 30 minutes). Such pull requests are usually written by sessions, whose commits are unsigned on purpose. Landing one means: put its change on the trunk as ONE commit signed by your own key, push that commit to the pull request's branch, wait for its checks, and have GitHub squash-merge exactly that commit. With `--queue` or `--prs`, `cake land` reads no plan; without them it is the slice landing of landing.md, unchanged. The code is `crates/cake/src/land_prs.rs`.

A dry run by default; only `--apply` acts, and the last line of a dry run names the exact command that does (the same words, then `--apply`). The trunk is the repository's default branch as GitHub says it, never assumed to be `main`. gh must talk to github.com, where the signed commit is pushed: a `GH_HOST` naming another host is refused. With `--apply`, before any signature, GitHub is asked whether the account gh acts as may push to the repository (`permissions.push`); if not, the run stops with nothing signed.

What it never does: push to a trunk (the push is built by `cake_core::trunk::commit_push_args`, which refuses one), send `bypass_rules` or any admin flag, merge while a rule is not passing, pass git a key or a signing option, delete a branch, or touch your checkout.

**The queue file** is declared data. Order in the file is the landing order:

```
repo = "bdelanghe/cake"
why = "the pull requests left after the 12-09 landing"   # optional, one line

[[pr]]
number = 218
why = "no card tells Bobby to run cake stand"            # optional, one line

[[pr]]
number = 219
head = "0123456789abcdef0123456789abcdef01234567"        # optional: the head it was queued at
```

An unknown key is an error, and so is a repeated number, a `why` of more than one line, a `head` that is not a full commit id, or a `repo` that is not `owner/name`. `--github-repo o/r --prs 218,219@<head>` is the same thing without the whys.

`head` ties the landing to what was read when the queue was written. `--at 218@<head>,219@<head>` does the same from the command line, for pull requests in the queue; it must agree with any `head` the queue gives. A dry run's last line puts an `--at` with the heads it read on the command that acts, so running that line signs only what the dry run showed. Without either, `--apply` signs whatever the head is when it runs. When a pull request's head on GitHub is neither that commit nor a commit this state directory signed in its place, it stops before any signature: "the head moved since it was queued". `--json` gives it back as `queued_head`.

**For each pull request, in order:**

1. Read it from GitHub (`GET …/pulls/{n}`). Merged into the trunk: `already-landed`, next. Merged into another branch, not open, its branch in a fork, or its head moved since it was queued: the run stops.
2. In cake's own bare clone (`<state>/clone`, made once and fetched into after; never your checkout), fetch the trunk's tip and the head commit.
3. Is the head already **signed and current**? Yes when it is the signed commit this state directory recorded for this pull request, it has exactly one parent, that parent is the trunk's tip or an ancestor of it, merging it into the trunk against that parent is clean and changes something, and GitHub says the commit is verified. Then there is no new signature. (A head signed earlier is not signed again just because another pull request landed since.) A recorded commit that still fits but that GitHub does not show as verified stops the run, since a second signature by the same key would fare no better: check that the key is registered with the GitHub account.
4. Otherwise cake builds one commit on the trunk's tip. Its tree is `git merge-tree --write-tree --merge-base=<base> <trunk> <head>`, where `<base>` is `git merge-base <trunk> <head>`. **Stacked:** when the head contains the recorded original head of another pull request (and the trunk does not contain that commit), the base is that original head, the newest such by commit count, so the commit carries only this pull request's own change. That other pull request must have landed **on the trunk**: merged, with the trunk as its base, and the commit it became (`merge_commit_sha`) in the trunk's history; if it has not, the run stops and says to land it first. **A base that is not the trunk** is allowed only for such a child: the pull request it is stacked on must be the one whose branch is its base. Otherwise the commit would carry the base branch's change onto the trunk under this pull request's name, so the run stops: "its base is <branch>, which this run does not know as landed and is not earlier in this queue: land that first or put it before this one; if it was landed by the old landing script, add --heads-from with that script's record, or let GitHub re-point this pull request to the trunk and run again". A child queued before its parent stops the same way, and the dry run shows it. Every queued pull request's head is read before any is built, so this holds for a child that GitHub already points at the trunk: it stands on its parent's head, which has not landed. A parent that is outside the queue and was never recorded is not seen; queue it, or pass `--heads-from`. A conflict stops with `conflict` and the files. No change left against the trunk stops. The message is the pull request's title, a blank line, then `- <subject>` for each non-merge commit the head has that neither the trunk nor the base has, oldest first. The title carries no `(#<n>)`: GitHub's squash of a one-commit pull request takes that subject and adds the number itself (the script's subjects had it, and landed as `… (#218) (#218)`).

   The recorded heads are those of `<state>/heads`. A state directory starts empty, so it does not know what the old landing script landed: `--heads-from <file>` (repeatable) reads that script's record (`~/.local/state/cake-land/landed-heads`, lines of `<pr> <original head>`) as original heads a later pull request may stand on. It is never read by default, and nothing in it counts as a commit this state directory signed.
5. `--apply` only: `git commit-tree -S`, under your own git configuration. cake passes no key and sets no option, so the key, its format and the signing program are yours, and so is the touch. If git makes no signed commit, the run stops and nothing was pushed. The line `<pr> <original head> <signed head>` is appended to `<state>/heads` and synced **before** the push. Then the signed commit is pushed to the pull request's branch with `--force-with-lease=refs/heads/<branch>:<the head read in step 1>`, full commit ids on both sides. A refused lease stops: "the branch moved since it was read; nothing was overwritten". A pull request whose base is not the trunk is pointed at it (`PATCH …/pulls/{n}`).
6. Wait for the checks of exactly that commit. It is done when every check the trunk's rules require (`GET …/rules/branches/{trunk}`, `required_status_checks`) has reported, no check of any workflow is queued or running, and that held on two readings 20 seconds apart. The newest run of each check name counts, so an older green run does not hide a newer one still going. A conclusion other than success, skipped or neutral stops the run, by name (`stale` too); a cancelled run gets 2 minutes to be replaced; 30 minutes at most. A read of the checks that fails is not "nothing has reported": after three failed reads in a row the run stops with what GitHub said (a rate limit, a token that expired). Rules that name no required check stop the command before anything is signed. Then a draft is marked ready (GraphQL `markPullRequestReadyForReview`) and the checks are waited for again; then cake waits until GitHub's `mergeable_state` is `clean`, `has_hooks` or `unstable` for that head (`dirty` stops with `conflict`; anything else after 10 minutes stops); then the checks are read once more.
7. Merge. The pull request is read once more, and a base that is not the trunk stops it (the merge would go there). Then `PUT …/pulls/{n}/merge` with `merge_method: squash` and `sha: <signed head>`, and nothing else in the body. Then cake waits until GitHub says it is merged (5 minutes): `landed`.

The first failure stops the run, and later pull requests are `not-reached`. Run it again: what landed is skipped, and a head that is still signed and current is not signed twice.

**One run per state directory.** The run that has the directory, a dry run included (it fetches into the clone), holds an operating-system lock on `<state>/lock` (`File::try_lock`) and writes its pid there. A second run stops before it reads anything: "another cake land is running here (pid N)". The operating system lets the lock go when the run ends, however it ends, a killed run included, so there is nothing to take over and nothing to remove by hand; the file itself stays.

**Run records, and `cake runs`.** Each `cake land --queue` / `--prs` run, a dry run included, writes one JSON record, `$RUNS_DIR/<UTC stamp YYYYMMDDTHHMMSSZ>-cake-land.json` (`RUNS_DIR` defaults to `~/.local/state/runs`), so you can check in on a run without owning it. It is the shape the landing shell scripts write (`runs.sh` reads either): `version` 1, `id`, `kind` (`cake-land`), `command`, `pid`, `pid_start` (when that pid started, as the operating system says: on Linux field 22 of `/proc/<pid>/stat`, on macOS `proc_pidinfo`'s seconds.microseconds; cake writes it, the scripts do not), `tty` (`none` without a terminal), `owner`, `mode` (`dry` or `apply`), `log` (null: this run's output is its stdout and stderr; a detached run names its `.out` file), `repo` (`owner/name`, once the queue is read), `started`, `last_update`, `total`, `current` (`owner/repo#N`, or null), `phase` (`reading`, `signing`, `pushed`, `waiting checks`, `waiting merge`, `landed`, `skipped`, `checked (dry)`), `landed`, `skipped` (pull requests already on the trunk), `state` (`running`, `done`, `stopped`, `killed`), `reason` (the stop message, or null) and `exit_code` (null while running). The run claims its file as a new one when it starts, and writes the record in it at once; when a run that started in the same second has the name, it takes `...-cake-land-2.json`, then `-3`, and its `id` follows the name. The whole file is rewritten atomically (`<file>.tmp.<pid>`, then a rename), mode 0644, at the start, at each step and at the end; `done` is a run that did all it was asked, `stopped` one that bailed, left a pull request unlanded or panicked. A record that cannot be written is said once on stderr and the run goes on. cake has no signal handler, so `killed` is never written by cake: a run that was killed stays `running`.

`cake runs` lists the records in `$RUNS_DIR`, one plain line per run, newest first: id, state, mode, the pull request it is at, landed and skipped of the total, last update, and the last line of the run's log when its record names one. A `running` record is marked `stale` unless its pid is still that run: the pid must exist (`kill(pid, 0)` does not say no such process; a pid of another user counts as there), and its start time must be the record's `pid_start`, since a pid is given again to other processes (in a fresh container, the same pid with the same command line is common). A record with no `pid_start` (a landing script's), or a pid whose start time cannot be read, is held to its command instead: the pid's whole command line (on Linux `/proc/<pid>/cmdline`, its words joined by spaces; on macOS `/bin/ps -ww -o command=`) must be the record's `command`, exactly. When that cannot be read either, the run counts as live. cake starts no `ps` on Linux. A record file that is empty is one `--detach` claimed for a run that has not written it (yet), and is listed as such. It only reads files: no GitHub call, nothing written.

`cake runs tail <id>` prints that run's line, then the last 40 lines of its log (the record's `log`; a run started in the foreground has none, and its output went where it was started). The log is read from its end (at most its last 64 KiB), and bytes that are not UTF-8 are shown as U+FFFD. `<id>` is the record's id, or its pid; when several records have that pid, the running one is taken, then the newest. An id with `/` in it, or one that starts with `.`, names no run. With no record by that id, it prints `$RUNS_DIR/logs/<id>.out` alone when there is one (a detached run whose record is not written yet, or that never started). It only reads.

`cake runs stop <id>` sends SIGTERM to a live run. It acts only when the record's `owner` is you (`id -un`, else `$USER`; a record's `owner` is written the same way) and the pid is still the run (as for `cake runs`). A record whose pid is 1 or less, or too large for a pid, is refused. A run that leads its own process group (`getpgid(pid)` is its pid; a detached run does) gets the whole group. A run that shares its terminal's group gets the signal alone. It says what it sent. It changes no record: the run writes its own, and a run killed by a signal stays `running` until `cake runs` marks it stale.

**One live run per repo.** `cake land --apply` is refused while an `--apply` record for the same repo says `running` and its pid is still that run (as for `cake runs`; a record with this run's own pid is an older run's, never a live one). The refusal names that run's id and pid, and nothing is signed or written. A live dry run is not a landing run: it refuses nothing here (one in the same state directory still holds that directory's lock). An `--apply` run also holds an exclusive lock on `$RUNS_DIR/<owner>+<name>.lock` until its end is written in its record (the operating system lets it go however the run ends), so two runs that start together, before either has written its record, cannot both go on: the second is refused. (`+` is in no GitHub owner's or repository's name, so two repos never share a lock.) A runs directory where the lock cannot be made (read-only, full, or under a file) does not stop the run: it is said once on stderr, and the run goes on, held to one run at a time only by its state directory's lock. A dry run is never refused.

**Detached runs.** `cake land --queue FILE --apply --detach` starts the same run again and returns within about two seconds. It first claims, as new files under one id, the record `$RUNS_DIR/<id>.json` and the log `$RUNS_DIR/logs/<id>.out` (`<id>-2` and so on when either name is taken), so the id it prints is the record's and the log's. The new process is the same cake program with the same words minus `--detach`. It has its own session and process group, no terminal, and stdin from `/dev/null`. Its stdout and stderr go to the log. Closing the terminal does not end it. It is told the id and the log through `CAKE_RUN_ID` and `CAKE_RUN_LOG`, which it removes from its environment at once (nothing it starts writes its record), writes its record in the file claimed for it, never another, and the record's `log` names the `.out` file. A run refused before it began (another run took the repo meanwhile) still writes `stopped`, with the reason, there. It takes the repo's lock itself (the starting command only checks it, for an early refusal). It keeps the rest of the environment, so a signing key held by your login agent still signs. The command waits, up to two seconds, until the run is past its locks (its record names a pull request) or has ended. When the run ended without writing its record, it removes the empty record, prints `<id> did not start (see <log>)` and exits 1. When the record says `stopped`, it prints `<id> stopped at once: <reason> (see <log>)` and exits 1. Otherwise it prints one line and exits 0: `started <id> (pid N, detached). Log: <path>. Check: cake runs   Tail: cake runs tail <id>   Stop: cake runs stop <id>` (with `; its record is not written yet` after `detached)` when the two seconds passed first). `--detach` without `--apply` is refused: a dry run is quick and stays in the foreground.

A wait is never silent: every failed GitHub read and every retry writes a line to stderr with GitHub's answer, and a wait for checks, for GitHub's word that it can merge, or for the merge to show, writes at least one line a minute naming what it waits for and the minutes elapsed (for checks, also the checks still pending or not yet reported).

**Signing ahead.** With `--apply`, before any waiting, cake goes through the whole queue once and signs and pushes every pull request that can be signed ahead, so the key is asked for at the start, back to back, and the waiting is unattended. A pull request can be signed ahead when the commit signed on today's trunk will still merge after the ones before it land. cake simulates the trunk after each earlier pull request (unsigned commits, local only, never sent) and requires `git merge-tree --write-tree --merge-base=<trunk today> <simulated trunk> <its commit>` to be clean. A pull request that fails that test, one stacked on a pull request that has not landed, and every pull request when the rules ask for an up-to-date branch (`strict_required_status_checks_policy`) is signed when the loop reaches it. `--one-at-a-time` turns signing ahead off. The dry run is the same pass without the signatures: it says for each pull request whether it would be signed at the start or when reached, and why.

The first commit signed ahead proves the key: after it is pushed, GitHub must show it as verified before any other is signed. If it does not, the run stops and says that the signing key is not registered for commit signing on the account; one signature was spent and one branch was rewritten, no more.

A signature or a send that fails while signing ahead (a touch that times out, a refused push) ends the run there, before anything lands: the pull requests signed so far are `signed-waiting`, the rest `not-reached`. That state is coherent, and a re-run is correct: the signed commits are recorded and on their branches, so they are read as signed and current and are not signed again, and the run goes on from the one that failed.

**The honest limit on signatures.** `required_signatures` makes GitHub check every commit of the pull request, so each pull request's commit needs its own signature from your key. One signature cannot cover a batch without bypassing the rule, and cake does not bypass it. What signing ahead buys is *when*: N touches in a row at the start (one, if your key or agent caches the touch), instead of one every few minutes for an hour. Two more limits, as built: a commit signed ahead is checked on the trunk as it was when signed, not on top of the pull requests that land before it (GitHub allows that merge unless the rules ask for an up-to-date branch, and then cake signs each one on the tip); and a run that dies after recording a signed commit and before pushing it signs that pull request again on the next run (one wasted touch).

**Output.** One line per pull request, result first, printed on stdout as soon as that pull request's result is known (in a dry run, as each is read; with `--apply`, as each lands or stops): `<state>: <number> <its why, else its title> (<detail>)`; a `stopped` or `conflict` line gives the reason in place of the name.

```
would sign: 218 no card tells Bobby to run cake stand (2 files, +5 -3; signed at the start)
would land: 219 a stand asks for a fresh shop snapshot (1 file, +4 -0)
landed: 218 no card tells Bobby to run cake stand (2 files, +5 -3; signed at the start)
stopped: 217 a check failed: unit=failure. It is not merged; the signed commit stays on its branch
```

The states: `landed`, `already-landed`, `would-land` (a dry run: already signed and current), `would-sign` (a dry run: needs a signature), `signed-waiting` (signed and pushed, not merged), `conflict`, `stopped`, `not-reached` (text lines write the hyphen as a space). `--json` prints one object, `{repo, trunk, why, apply, prs: [{number, why, title, branch, head, state, detail, signed_head, stacked_on, queued_head}]}`, once, at the end: `head` is the head GitHub had when the run first read it, `stacked_on` the pull request it was merged against, `queued_head` the head the queue names for it. Progress during `--apply` (signing, sending, waiting) goes to stderr. The exit is 0 when every pull request landed (or, in a dry run, would), and 1 otherwise.

**State**, in `--state` (default `$XDG_STATE_HOME/cake-land/<owner>-<name>`, `~/.local/state` without the variable): `clone` (the bare clone), `lock` (the running run's pid, as above), `heads` (the signatures made, as above), `land.jsonl` (one JSON line per event: `{time, repo, pr, event: "signed"|"pushed"|"merged"|"stopped", head, signed_head, detail}`) and `message-<pr>.txt` (the message of the last commit signed for that pull request). Two environment variables exist for the tests only: `CAKE_LAND_POLL_MS` replaces the length of every sleep, and `CAKE_LAND_REMOTE` replaces the URL the clone fetches from and pushes to (otherwise `https://github.com/<owner>/<name>.git`, with your own git credentials).

## Shelf life

A slice is fresh until it is `stale_after` old, then stale: the default is 7 days (`[meta] stale_after`, or per slice; `14d` in the example above is an override). `cake ice` stamps each slice's `baked` time into cake.lock and re-icing keeps it. `show --foryou` lists the stale slices oldest first with land / fridge / toss. The fridge stops the clock (`[fridge] since = "YYYY-MM-DD"`). `toss` takes a slice out of the plan and logs it in `cake.oplog`; `undo` puts the last toss back; `toss` does not rewrite the wip (only `cake stand --apply` does).

## Naming

See naming.md: `cake plate <slice>` / `unplate` (or `pin` / `unpin`; planning → plated: PR ready, held still by `ice --check`); every body opens with a glance `n/m · outcome · phase` and the why in one sentence. Slice ids are stable (`Cake-Slice` trailer); a slice `outcome` makes the PR title `<n>/<m> <outcome>`; `[meta] branch` names new branches; an open PR keeps its head.

## GitHub wire types are generated

`crates/cake-gh/src/generated.rs` is generated, never edited: `crates/cake-gh/spec/github-subset.json` is the part of github/rest-api-description (pinned by commit) that cake reads and sends (pulls, reviewers, assignees, labels, stacks, merge-async, check-runs, branches) and `cargo run -p cake-gh-gen -- subset <api.github.com.json> <commit>` then `-- generate` (typify) rebuild both. A test regenerates and fails on any difference; recorded real replies (`crates/cake-gh/tests/golden`, re-recorded by `RECORD.sh`) must parse into the generated types, and every request body cake builds must be a value of its generated request type. The GraphQL draft/ready mutations are checked against an extract of GitHub's published GraphQL schema.

## Workspace

`crates/cake-core` (plan, hunks, resolve, ice/lock; no jj-lib), `crates/cake` (the CLI and its tests), `crates/cake-gh` (typed PR/Stack requests, `Fake` state machine, loopback client, fakehub), `crates/cake-gh-gen` (the generator), `crates/jj-verbs` (see "jj or git?"). cake's own CI (`.github/workflows/check.yml`) runs `cake ice --check` over `cake/self`, cake's history after the prototype cut by crate.

## The design system (Storybook)

`design/` hosts cake's tokens and components outside the plan pipeline, for screen-reader users to read with a keyboard, not just look at. `design/tokens.json` (W3C Design Tokens Community Group format) is the one source of truth for colour, radius, border, shadow and font-family tokens; `bun design/gen-tokens.ts` renders it to `design/tokens.css`, which `crates/cake/src/ui.rs` `include_str!`s — the UI and the design system read the same tokens and cannot drift. `cake ui parts --out DIR` writes one HTML fragment per UI component and state that `crates/cake/src/parts.rs` names, rendered by the exact functions `cake serve ui`'s pages call, plus `ui.css` and a `parts.json` index; it is dev-only tooling (left out of the printed `cake` usage on purpose) that `design/storybook/`'s story generator reads to build one Storybook story per part. `just design` runs the whole chain into `design/storybook-static/`, a static build to mount at `/cake/` (see `design/README.md`).

