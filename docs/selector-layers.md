# Qual, selector, match: selectors that do not know where things are

Status: Rust, SQL, TypeScript, JavaScript, Svelte and workflow selectors resolve at freeze. Source: Bobby, 2026-12-16, by way of the Coordinator.
This builds on [selectors.md](selectors.md), whose tree-sitter engine is built. It
also builds on the names registry, which is JSONL in cake and keyed per target.

## The problem

Today a name's selectors are the implementation projected backwards. They record
where the thing was when someone looked:

```json
{"name":"pay.orders","type":"ledger","value":[{"type":"file","path":"crates/clax-store/src/orders.rs"}]}
```

A `file` or `quote` selector carries a path. A `tree-sitter` selector carries a path
and a query. Move the file, rename the crate, or split the module, and the selector
is wrong while the code is right.

## Three layers

| Layer | Says | Knows | Lives in |
|---|---|---|---|
| **Qual** | why: what must be true | nothing about code | `.qual` records |
| **Selector** | what thing to look for | a node kind, a name or pattern, a structural position | the names registry |
| **Match** | where that thing is at one commit | file, byte and line span, blob, node-text hash | the frozen plan, and nowhere else |

A selector holds no path, no line, no hash, and no knowledge of where the thing is.
A match is always computed, never written by hand, and never written back into the
selector.

## A selector

A registry token's `value` is a list of selectors. A place any of them matches
belongs to the name.

```json
{"name":"pay.orders","type":"ledger","description":"…","value":[
  {"kind":"table","name":"credit_orders"},
  {"kind":"table","name":"payment_events"},
  {"kind":"impl","of":"OrderStore","in":[{"crate":"clax-store"}]},
  {"kind":"migration","creates":"credit_orders"}
]}
```

| Field | Meaning |
|---|---|
| `kind` | the node kind: `fn`, `struct`, `enum`, `trait`, `impl`, `const`, `table`, `migration`, `route`, `test`, `component`, `workflow` |
| `name` | the exact symbol name |
| `pattern` | a regex over the symbol name, used instead of `name` |
| `of` / `for` | for `impl` only: the type it implements, and optionally the trait (`impl Store for OrderStore` is `{"of":"OrderStore","for":"Store"}`) |
| `creates` / `alters` | for `migration` only: the table the migration's SQL creates or alters |
| `method` / `route` | for `route` only: the lowercase HTTP method and exact URL, or use the method with a regex in `pattern` |
| `in` | the structural position: a chain from outside to inside of `crate` (a Cargo package name), `package` (an npm package name), `module`, `impl`, `fn` or `component`. Each step is a name, never a directory. |
| `expect` | `one`, the default when `name` is given, or `some`, the default for `pattern` |

The registry refuses `path`, `line`, `span`, `sha`, `exact`, `prefix` and `query` keys in a
selector of this form. The old `file`, `quote` and `tree-sitter` selectors still
resolve until the clax entries have moved over. After that, they are removed (see
Build order).

## How each kind resolves

Syntax resolves in-process with libraries. Git supplies the files and manifests
from the commit being resolved. For example, `crate` is found
from each `Cargo.toml`'s `[package] name`. They are never stored in the selector.

| Kind | Rust (tree-sitter-rust) | TS / JS (tree-sitter-typescript) | Svelte (tree-sitter-svelte-ng) | SQL / YAML |
|---|---|---|---|---|
| `fn` | `function_item`, including methods in an `impl_item` | `function_declaration`, `method_definition`, and `variable_declarator` holding an arrow or function expression | | |
| `struct` `enum` `trait` `const` | the matching `*_item` | | | |
| `impl` | `impl_item`, filtered by `type` and by `trait` | | | |
| `test` | a `function_item` with `#[test]` or `#[tokio::test]`, or a `mod` with `#[cfg(test)]` | a `test(…)`, `it(…)` or `describe(…)` call whose first argument is the name | | |
| `component` | | a function returning JSX | the whole component, named by its file stem | |
| `route` | an axum `.route("<url>", <method>(handler))` call, plus its handler `fn` | | | |
| `table` | | | | the `CREATE TABLE <name>` statement, in `.sql` files or in a Rust string literal (raw or plain) |
| `migration` | one string element of a `const` array named with `MIGRATIONS` | | | the whole migration file |
| `workflow` | | | | the whole GitHub workflow file, named by its top-level YAML `name` |

Cake parses `.sql` files and Rust string literals with `sqlparser`'s SQLite dialect.
A `table` match covers the `CREATE TABLE` statement's own lines, including
`CREATE TABLE IF NOT EXISTS`. In Rust those lines are mapped back to the source
literal. Strings that do not parse as SQL are ignored. This replaces `refined_by`
from selectors.md.

A `migration` match covers the whole array element or the whole `.sql` file.
Migration filenames contain `migration` (case-insensitive) or start with a
numeric version followed by an underscore or hyphen. Use `creates` for
`CREATE TABLE` and `alters` for `ALTER TABLE` or `CREATE INDEX … ON`.
The `crate` scope also applies to `.sql` files under a Cargo package.

TypeScript and JavaScript function, component and test matches support `.ts`,
`.tsx`, `.mts`, `.cts`, `.mjs` and `.js` as applicable. The `package` scope
reads the nearest npm package manifest at the frozen commit. Use `component`
or `fn` to scope a selector to an enclosing TSX component or script function.

Axum routes support `get`, `post`, `put`, `delete` and `patch`, either
bare or qualified with `axum::routing::`. A route hit counts once for `expect`.
Cake pins its call and any uniquely named plain handler function in the same
Cargo package. TypeScript routes are not resolved yet.

Workflow names are read in-process with `serde_yaml` from files directly in
`.github/workflows`.

## Freeze resolves; nothing writes back

1. **Resolve at freeze.** When cake computes a plan hash (a plan dry run,
   `cake plate`, or a signed order's hash), it first resolves every selector of
   every name the plan's quals cite, at the batter commit. The freeze fails, naming
   the selector, if:
   - the selector has no match;
   - it expects `one` and gets more than one (the error lists every candidate as
     `file:line`);
   - a candidate file does not parse cleanly.
2. **The matches are pinned in the frozen plan.** Each match is one record:
   `{name, selector index, file, start..end lines, blob sha, node-text sha256}`.
   The records are part of the plan hash's inputs, so a signature covers exactly
   what was matched.
3. **The selector never stores its match.** Nothing writes paths, spans or hashes
   to the registry or to a `.qual`. The next freeze resolves again from scratch.
4. **Drift is reported, not fixed.** At the next freeze, each new match is compared
   with the last frozen plan's:
   - *moved*: same node-text hash, different file or lines;
   - *changed*: same position, different text;
   - *split* or *merged*: the number of matches changed;
   - *gone*: the selector no longer matches, which fails the freeze as in rule 1.

   Drift goes in the plan's report and the slice's pressure (selectors.md,
   Pressure). It is never silently re-pinned.

## Cut from matches

A slice's patch is the changed lines (base..batter) that fall inside its matches'
spans. Removed lines are resolved against the base tree. The changed line stays the
atom (selectors.md, What a selection is), and `ice`'s invariant is unchanged: every
changed line is owned once, by one slice or by the fridge. Paths reach the cut only
through matches.

## Prior art, and what is taken

- **SCIP symbols** (`scheme manager package version descriptors`). The `in` chain
  is SCIP's descriptor chain without the scheme, the version and the indexer:
  `crate clax-store → impl OrderStore → fn grant` reads like
  `cargo clax-store . OrderStore#grant().`. cake prints a match's position in that
  form. It does not run an indexer, because rust-analyzer is a subprocess and a
  build.
- **tree-sitter queries and `tags.scm`.** Every kind compiles to a tree-sitter
  query, using the grammars' own definition tags where they exist. Queries are
  cake's compiled form, never the registry's stored form.
- **Semgrep `pattern-inside`, and GritQL `within`.** These are prior art for `in`:
  a position is a containing structure, not a location. Their pattern languages are
  not adopted. A selector is a small fixed record, so a registry stays reviewable
  and the freeze stays fast.
- **dev-contracts** (`contracts.toml` and its lock). This is the same split: a
  declaration, a resolution, and a lock that is derived and never edited.

## Acceptance: clax `pay.*`

The `pay.*` entries of the clax registry are rewritten in this form as the test
fixture. The test runs the freeze at clax commit 38c5090b. For every pay name, it
checks that the matches reach the same base..38c5090b hunks as the entry's current
path selectors do. Any hunk only one side reaches is a failure, listed by
`file:line`.

## Build order

Each step is its own small ready PR:

1. This note.
2. **Built.** Selector schema and Rust kinds (`fn`, `struct`, `enum`, `trait`, `const`, `impl`,
   `test`), with the freeze check, ambiguity, and match records in the plan hash.
3. **Built.** SQL: `table` and `migration` through `sqlparser`, in `.sql` files and Rust
   strings.
4. **Built.** TS and JS `fn` and `test`, TSX and Svelte `component`, Rust Axum `route`, and GitHub `workflow`.
5. The clax `pay.*` fixture at 38c5090b, and cutting from matches.
6. Drift report at freeze.
7. Remove `file`, `quote` and path-bearing `tree-sitter` selectors from the
   registry.
