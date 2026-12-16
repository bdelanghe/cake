# Named semantic selectors: a slice is what its records say, found in the code

Status: the tree-sitter engine is built; selectors that carry no path are designed in
[selector-layers.md](selector-layers.md). Source: Bobby, 2026-12-03. This builds on two earlier
pieces of prior art in `~/.lobby/ops/decisions/`:
- `BRIEF-2026-11-12-cake-named-selectors.md`: the changed line as the atom, and
  witnesses;
- `CAKE-QUALIFIER-TDD-2026-10-29.md`: red, link, gate, close (see
  [qualifier.md](qualifier.md)).

## The change

Today a slice's `take` holds jj-style filesets, path globs and `path#id` hunk ids.
Those are references to blobs and hunks, so they break on every amend, and they are
written after the code: existing code gets classified into slices.

The change reverses that order. Each slice owns **named semantic selectors**:
- **A qualifier record says what the selector must find.** This is the spec.
- **The selector implements that as a query over the code.** It works on syntax,
  symbols, tests, docs or any file.
- **The query decides what goes into the slice's patch.** Neither cake nor a person
  lists the hunks.

The working model stays flat. `main` plus one commit on top is the only state; the
commit itself barely matters. Every slice's patch is derived from that one commit by
its selectors.

## The order is test-driven

1. **Record (red).** A qualifier record states what must become true: "the retry
   budget is bounded", "`cake ls` prints selectors". The record exists before any
   code.
2. **Name a selector.** It references the record's origin id and states, as a query,
   where that change will live: the function, the test and the doc section. On the
   current tree it selects **nothing**. An empty selection is the expected red
   state, not an error.
3. **Implement.** Code is written. The selector starts to find it, and its selection
   grows from empty.
4. **Witness (green).** The selector's witness command (its test) fails on the tree
   without the selection and passes on the tree with it.
5. **Land.** The slice merges. `cake sync --apply` resolves the record with
   `--ref git:<sha>`, as qualifier.md already describes.

Classifying existing code is still possible, with `cake classify` proposing
selectors for unclaimed lines. It is the secondary path: such selectors are marked
`origin = "backfill"` and counted separately, the same way qualifier.md counts reds
recorded after their fix.

## A selector

Selectors live in `cake/selectors/<name>.toml`, one file each, so a selector's
history is its own file's history:

```toml
name    = "retry-budget-bounded"
record  = "<64-hex qualifier origin id>"   # what this selector must find; required
side    = "both"                           # after (added), before (removed), or both

[[find]]                                   # every [[find]] is ORed
engine = "tree-sitter"
lang   = "rust"
query  = '''(function_item name: (identifier) @name (#eq? @name "retry_budget")) @item'''

[[find]]
engine = "tree-sitter"
lang   = "rust"
query  = '''(function_item name: (identifier) @name (#match? @name "^retry_budget_")) @item'''
paths  = "crates/**/tests/**"              # optional narrowing

[witness]
run = "cargo test -p cake-core retry_budget"
```

A slice names its selectors instead of `take`:

```toml
[[slice]]
id      = "pr/retry-budget"
selects = ["retry-budget-bounded", "retry-budget-docs"]
```

**Engines**, from cheapest to deepest. They are the same layers as ci-workflows'
code-structure work (PIPELINE.md, "Code structure"):

| Engine | Selects | Needs |
|---|---|---|
| **path** | whole files by glob, for generated or binary files | nothing |
| **text** | lines matching a pattern in a path set | nothing |
| **tree-sitter** | syntax nodes by query: items, blocks, test functions, Markdown sections, TOML tables | the grammar, compiled in |
| **native** | items by the language's own path: `syn` item paths for Rust, for example `cake_core::sync::retry_budget` | the parser |
| **symbol** | a SCIP symbol's definition, every reference to it, or both | a SCIP index (`rust-analyzer scip`) |
| **rewrite** | the lines a rewrite explains, for example renaming `Foo` to `Bar`, replayed on the base and checked against the wip | the rewrite tool |

jj filesets and `path#id` hunk ids are removed from the plan language. Path globs
survive only as the `path` engine and in `[fridge]`.

## What a selection is

- **The atom is the changed line, not the hunk.** A selector resolves to spans: on
  the wip tree for added and changed lines, and on the base tree for removed lines
  (`side`). The slice's patch is the base..wip changed lines that fall inside its
  selectors' spans. A new file falls entirely inside whatever item selects it.
- **`ice` keeps its invariant at line level.** Every changed line is owned exactly
  once, by one selector or by the fridge. Slices applied in order, plus the fridge,
  rebuild the wip's tree. Line-level partial patches are applied by rewriting each
  file from its selected line set, as `bake` already does for hunks.
- **cake.lock records each selector's resolution:**
  - selector name and file hash;
  - engine and grammar or tool version;
  - the resolved spans;
  - a hash of the selected lines.

  An unchanged resolution is a cache hit.

## Pressure

Every re-resolve (an amend, a rebase onto a newer `main`, an edited selector)
compares each selection with the lock. That comparison is the pressure:

| Signal | Meaning | What cake does |
|---|---|---|
| **empty** | the record has no code yet | red: shown as work to do; never an error |
| **grew** | the selector now finds more | shown with the new spans; the slice's PR updates |
| **shrank** | some code it found is gone or moved | shown; if the witness still passes it is fine |
| **vanished** | it found something and now finds nothing | the record's claim is at risk; shown first |
| **overlap** | two selectors claim the same line | `ice` refuses until one narrows, or one names the other in `except` |
| **crumbs** | a changed line no selector claims | the pressure to write a record and a selector, or to fridge it with a reason |

Overlap is not settled by plan order. Order-based ownership would make a slice's
meaning positional, and the selector is printed in the PR body, so it has to stand
alone.

## The PR is generated from the same records

The records and selectors that cut the slice also write its PR. Nothing in a PR is
typed by hand (`docs/reference.md`, "Where a PR's title and body come from"):

| PR field | Comes from |
|---|---|
| **title** | the record's summary |
| **why** | the record's detail |
| **what it contains** | each selector's name and query, and the spans it resolved to |
| **proof** | the witness result before and after; `ice`'s line count for the slice |
| **what changed since the last serve** | the pressure signals: grew, shrank, vanished, overlap |
| **inputs hash** | `cake-pr/<version>` sha256 over the records, the selector files and the lock entries, so any change re-renders the body; kept out of the PR text (`qual::Fields::inputs`) |

A reviewer reads what the slice must do and the query that found it, not a list of
hunks. A slice whose record is missing is held, as `qual.rs` already does for a
slice with no `intent`.

## Prior art and tools to build on

- **dev-contracts** (bounded-systems/dev-contracts, 2025). Bobby's earlier version of
  the same idea for project structure. `contracts.toml` declares what should exist,
  each entry with a `purpose`. Its tools validate the repo against the contract,
  generate files from it, extract from existing files, and lock the resolved state
  in `contracts.toml.lock`. Here the declaration is the record, the selector is the
  entry, validate is resolve plus pressure, generate is the PR body, extract is
  `cake classify`, and the lock is `cake.lock`.
- **ast-grep.** Named structural rules (`id`, `message`, `rule`) over tree-sitter,
  with a Rust library (`ast-grep-core`). This is the closest ready-made engine for
  a selector's `find`, and it is in cake's language.
- **Rule metadata in Semgrep and CodeQL.** Semgrep rules carry `id` and `message`;
  CodeQL queries carry `@name`, `@description` and `@id`. Both precedents say a
  query is a named, documented artifact. cake follows that shape, without either
  engine.
- **tree-sitter `tags.scm`.** Per-grammar definition and reference queries, already
  written for most languages. These can be the default "this item" selector.
- **GritQL** (Biome). A query and rewrite language; a candidate for the `rewrite`
  engine.
- **difftastic and GumTree.** Syntax-aware diffs. GumTree's move detection tells
  "shrank" apart from "moved", so the pressure signal is honest.
- **mergiraf.** A syntax-aware merge driver. It makes rebases of the one commit
  conflict less, so selectors re-resolve over cleaner trees.
- **SCIP** (`rust-analyzer scip`). The `symbol` engine, shared with ci-workflows'
  code-graph.
- **cargo-semver-checks.** The witness for a "preserve" slice, where the public API
  is unchanged.
- **jj-hunk** (already ported into `jj-verbs`). Its query language is replaced
  here, but its hunk model stays useful for the line-level apply.

## Build order

1. **Lines, not hunks.** Move `resolve` and `ice` to the changed-line atom, keeping
   the current `take` working, so the invariant is proven before selectors depend on
   it.
2. **Selectors with the tree-sitter engine.** Covers Rust, TypeScript, Python, Nix,
   Markdown and TOML. Adds `cake/selectors/*.toml`, `selects`, and the lock's
   resolution record. Includes `cake select <name>` to print a selection, and
   `cake red <kind> <loc> <msg> --selector <name>`, which records the qualifier
   record (as qualifier.md's `cake red`) and writes an empty selector beside it.
3. **Pressure.** The table above appears in `cake show`, `ice` and the PR body.
4. **Witness.** Runs before and after per selector, recorded in the lock.
5. **The native, symbol and rewrite engines.** Then `cake classify` for backfill.
6. **Remove filesets and hunk ids** from the plan language. Migrate `cake/self` and
   `slice/` plans.

## Measure

Over a series, three numbers say whether this works:
- the share of selectors whose first resolution was empty, against those marked
  `backfill`;
- how often each pressure signal fires per rebase;
- how many crumbs remain at serve.

If most selectors are backfilled, the test-driven loop is not happening, and the
work is still classifying code after it is written.
