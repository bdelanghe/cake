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

## Phases: draft, then pin, then continue
"There is a time for planning and then there is what already happened." Every derived PR body opens with a glance:

    > **1/15 · Agents run from pinned binaries · planning**
    > <the first sentence of the slice's ## Why>

- **planning:** the slice's PR is a draft and free to change.
- **pinned:** `cake pin <slice>` records the slice's tree and the sha256 of its PR body in `cake.pins`. `cake serve pr` then marks
  its PR ready for review, and `cake ice --check` fails if the slice's tree or PR body moves, until `cake unpin <slice>`.
- **ready:** a slice with `draft = false` that is not pinned.
- **merged:** GitHub's state; nothing for cake to hold.
CI status is not in the glance. It is GitHub's to show and it changes after the body is written.
