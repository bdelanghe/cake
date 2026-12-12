# Naming: what people read, and what stays stable

- **The slice id is stable.** It names the slice in the plan and the lock, and every baked commit carries it as a `Cake-Slice: <id>` trailer.
  Renaming what people read never renames the slice.
- **The PR title is what people read.** With an `outcome` on the slice it is `<n>/<m> <outcome>`, e.g. `1/15 Agents run from pinned
  binaries`, where n of m is the slice's place in its stack. The outcome is at most `[meta] title_words` words (default 6), and
  `cake ice` (so `ice --check` too) fails a longer one. The conventional commit subject (`test(agents): …`) moves to the first line of
  the body. Without an outcome, the subject stays the title.
- **Branches.** `[meta] branch = "stack/{n}-{slug}"` names new branches (`{n}` the slice's place, `{slug}` the outcome's first three
  words, `{id}` the id). A slice with `head = "…"` keeps that branch.
- **An open PR keeps its head branch.** Measured on bdelanghe/cake on 2026-10-28: renaming a PR's head branch with
  `POST /repos/{o}/{r}/branches/{branch}/rename` (201) left the PR's head at the old name and CLOSED the PR (throwaway PR #16).
  So the head of an open PR is pinned (`head`), and only new stacks follow the naming rule.

## The shop's words
- **batter:** the wip, the one commit everything in flight is mixed into.
- **cut:** the file that slices the batter, `cake/slice/cut.toml` (first named `pr.toml`); `cake plan` drafts it. Cutting the
  slices into branches is `cake bake --apply` today; the design note renames that step `cake cut`.
- **bake:** in the shop's flow, the batter bake: the whole wip builds and passes its tests before anything is cut. Not built yet.
- **plated:** a slice done planning (below); `cake plate` and `cake unplate`, first named `pin` and `unpin`.
- **torte:** layers stacked and merged one by one (`cake torte`, `refs/cake/torte/<name>/…`; docs/torte.md where it has landed).
- **bakehouse:** an owner whose repositories the cake shop shows; its bakers are the wips there, and its head baker is the
  operator's pick (`CAKE_HEAD_BAKERS="owner=claxbot"`).

## Phases: draft, then plate, then continue
"There is a time for planning and then there is what already happened." Every derived PR body opens with a glance:

    > **1/15 · Agents run from pinned binaries · planning**
    > <the first sentence of the slice's ## Why>

- **planning:** the slice's PR is open and ready for review (cake opens no drafts) and free to change. In every repository no
  assignee or reviewer is requested unless that PR's head checks are passing right now, so a slice whose checks are pending or
  failing pings nobody. When a PR's checks fail, `cake serve pr --update` takes the assignees and reviewers the slice names
  off it (anyone else GitHub has stays), and asks them again once its checks pass; while they fail, `ice --check` counts
  people held back as matching the plan. Where the base branch's rules require named checks, those are the ones that count.
- **plated:** `cake plate <slice>` records the slice's tree and the sha256 of its PR body in `cake.pins`. `cake ice --check` fails if the slice's tree or PR body moves, until `cake unplate <slice>`. The
  glance still prints this phase as `pinned`: changing the word changes every plated body, so it waits for a re-plate.
- **ready:** every PR is ready for review from the start; people are requested only while its head checks pass.
- **merged:** GitHub's state; nothing for cake to hold.
CI status is not in the glance. It is GitHub's to show and it changes after the body is written.
