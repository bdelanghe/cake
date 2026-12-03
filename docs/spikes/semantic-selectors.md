# Spike kickoff: semantic selectors

| | |
|---|---|
| **Owner** | personal break-glass session, with agents |
| **Started** | 2026-12-03, overnight |
| **Timebox** | until the weekly usage resets (Thu 08:00), then review |
| **Design** | [../selectors.md](../selectors.md) |
| **Decision in facto** | `decision:cake:semantic-selectors-answer-to-qualifier` |

## The question

Can a slice be defined before its code exists? That means a qualifier record says
what must become true, and a named selector finds the code that does it. The cut,
the PR and the drift report all follow from those two, with no hunk ids or line
numbers anywhere.

## Hypotheses, each with the result that would disprove it

1. **The changed line works as the atom.** `ice` stays exact (every changed line
   owned once; slices plus fridge rebuild the wip) on cake's own history.
   *Disproved if* line-level apply cannot rebuild the tree byte for byte on
   `cake/self`.
2. **A selector starts empty and grows.** Writing record, then selector, then code
   for one real cake feature gives the sequence empty, then grew, then a passing
   witness. *Disproved if* the selector has to be rewritten after the code exists
   in order to find it.
3. **Pressure is real signal.** Rebasing the wip onto a newer `main` produces
   grew/shrank/vanished/overlap signals that a reviewer would act on. *Disproved
   if* most signals are noise from formatting or moved code.
4. **The PR writes itself.** Title, why, contents, proof and changes since the
   last serve all render from records, selectors and the lock. *Disproved if* any
   field needs typed text.

## Scope

**In scope:**
- Build steps 1 and 2 of the design: the line atom, then selector files with the
  tree-sitter engine, `cake select`, and `cake red --selector`.
- One real feature built red-first with it.

**Out of scope:** the symbol and rewrite engines, `cake classify`, and removing the
old `take`.

## Tools to try first

- **ast-grep-core** as the engine behind a tree-sitter `find`. It has rule files
  with an id and a message, and it is Rust.
- **tree-sitter `tags.scm`** for "this item" selectors.
- **GumTree** or difftastic, only if hypothesis 3 needs move detection.

## Work queue

At most three agents at once (fleet rule):

| # | Work | Depends on |
|---|---|---|
| 1 | Line atom in `resolve` and `ice`, with `take` still working; test on `cake/self` | none |
| 2 | `cake/selectors/*.toml`, `selects`, tree-sitter `find` via ast-grep-core, `cake select`, lock resolution record | 1 |
| 3 | `cake red ... --selector`: the record plus an empty selector, committed together | 2 |
| 4 | Pressure table in `cake show` and `ice`; PR body sections from records and selectors | 2 |
| 5 | Dogfood: one cake feature built red-first through 2–4; report the empty→grew→green trail | 3, 4 |

## Done when

- [ ] each hypothesis is marked held or disproved, with the evidence (command
  output, lock diff);
- [ ] the measures in selectors.md are taken once on the dogfood feature;
- [ ] the next step is written up: either continue to build steps 3–6, or change
  the design.
