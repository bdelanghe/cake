# Qual, selector, match: selectors that do not know where things are

Status: Rust, SQL, TypeScript, JavaScript, Svelte, workflow and Markdown selectors resolve at freeze. Source: Bobby, 2026-12-16, by way of the Coordinator.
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
| `kind` | the node kind: `fn`, `struct`, `enum`, `trait`, `impl`, `const`, `class`, `type`, `interface`, `module`, `table`, `migration`, `route`, `test`, `component`, `workflow`, `section`, `row`, `item` |
| `name` | the exact symbol name |
| `pattern` | a regex over the symbol name, used instead of `name` |
| `of` / `for` | for `impl` only: the type it implements, and optionally the trait (`impl Store for OrderStore` is `{"of":"OrderStore","for":"Store"}`) |
| `creates` / `alters` | for `migration` only: the table the migration's SQL creates or alters |
| `method` / `route` | for `route` only: the lowercase HTTP method and exact URL, or use the method with a regex in `pattern` |
| `in` | a chain from outside to inside of `crate` (a Cargo package name), `package` (an npm package name), `module`, `impl`, `class`, `fn`, `component`, `doc` or `section`. Each step is a name, never a directory. |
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
| `struct` `enum` `trait` | the matching `*_item` | | | |
| `const` | `const_item` | a `const` declarator (not `let` or `var`), with its declaration and `export` when it is the only one | | |
| `class` | | a `class_declaration` or `abstract_class_declaration`, with its `export` | | |
| `type` `interface` | | a `type_alias_declaration` or `interface_declaration`, with its `export` | | |
| `impl` | `impl_item`, filtered by `type` and by `trait` | | | |
| `module` | the whole module source file or an inline `mod` body and its declaration | the whole script file, named by its file stem | | |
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

TypeScript and JavaScript selectors support `.ts`, `.tsx`, `.mts`, `.cts`,
`.mjs`, `.cjs` and `.js` as applicable. A script `module` uses the file name
without its last extension, so `fake-stripe.test.mjs` matches
`{"kind":"module","name":"fake-stripe.test","in":[{"package":"clax-worker"}]}`.
The `package` scope reads the nearest npm package manifest at the frozen commit.
Use `component`, `fn` or `class` to scope a selector to an enclosing TSX component,
script function or class: `{"kind":"fn","name":"list","in":[{"class":"BotView"}]}` is
the `list` method of class `BotView`.

Axum routes support `get`, `post`, `put`, `delete` and `patch`, either
bare or qualified with `axum::routing::`. A route hit counts once for `expect`.
Cake pins its call and any uniquely named plain handler function in the same
Cargo package. TypeScript routes are not resolved yet.

Workflow names are read in-process with `serde_yaml` from files directly in
`.github/workflows`.

Markdown selectors use CommonMark with pipe tables, parsed in-process from
`.md` files. A `doc` scope names the file stem. An enclosing `crate` or
`package` scope can distinguish docs with the same stem.

| Kind | Text matched by `name` or `pattern` | Lines pinned |
|---|---|---|
| `section` | The heading text with inline markup as written. Scopes can name enclosing headings in order. | From the heading through the line before the next heading of the same or higher level, or through the end of the document. |
| `row` | The first cell of a table body row with inline markup stripped. | The row's single source line. |
| `item` | A top-level list item's source text after its list marker, including continuation text. | The list item and its continuation lines. |

A section scope narrows this route to one table.

```json
{"kind":"row","name":"POST /_clax/stripe/webhook","in":[{"doc":"contract"},{"section":"The route table"}]}
```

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

### Match attachments

Kind selectors also pin related source lines. Each attachment carries the name
and selector index of its item, its own file, line span, blob SHA and text hash,
and an `attached: true` flag. Match records sort by file and start line.

- A Rust `use` or a TypeScript or JavaScript `import` follows the items matched by
  the same registry name when every imported name appears at least once and all
  its uses in the file are inside those items. The resolver checks local
  identifier occurrences in the syntax tree. It keeps a grouped or multiline
  statement together and pins it to the first matched item that uses it. Imports
  with no explicit names stay where they are. A whole-file Svelte component match
  already covers its script imports.
- A match for a Rust module source file includes the parent file's `mod x;`
  declaration, including visibility and outer attributes such as `#[cfg(test)]`.
- Consecutive `//` or `/* */` comments directly above an item follow it. A blank
  line ends the block. Doc comments stay in the item's span.
- A matched Rust or script test, module or fn (the helper a test reads its data
  through, or code that embeds it) follows literal paths to UTF-8 data
  files in the frozen tree. Rust resolves literals from the nearest `Cargo.toml`,
  and `include_str!`, `include_bytes!` and `include!` from the source file's
  directory. Scripts resolve local reads and relative imports from the script's
  directory. A directory literal covers all data files beneath it. Each
  attachment spans the whole file and hashes its text. If an unmatched item
  in the same crate or npm package names the file, the resolve report lists it
  as `shared data` and the resolver skips the attachment. A literal that names
  the repository root, a whole crate or package directory, or a directory that
  holds the naming file's own crate attaches nothing (`".."` from a test would
  name everything); a sibling crate's fixture directory is fine.

## Cut from matches

A slice's patch is the changed lines (base..batter) that fall inside its matches'
spans. Removed lines are resolved against the base tree. The changed line stays the
atom (selectors.md, What a selection is), and `ice`'s invariant is unchanged: every
changed line is owned once, by one slice or by the fridge. Paths reach the cut only
through matches.

### The stack and the lines no selector reaches

- **Stack.** An intent tagged `after:<slug>` makes its quality's slice stand on that slice.
  The plan writes the slices in that order, and `cake deps` does not re-chain a stack the
  quals declare. A freeze is refused when an `after:` names no other slice, when one quality
  names two, or when the tags form a cycle.
- **New symbols follow their slice.** Some added lines are reached by no match: an enum
  variant, a match arm, a list entry, a manifest line. Such a line goes to a slice when every
  identifier it names that the base lacks also appears in some slice's own added lines. It
  goes to the first slice in stack order by which all of those identifiers exist.
  - A line that names no new identifier stays in the fridge, and so does a line naming one
    that only the fridge has. A running total such as `last_seq: 136` is one of these.
  - Whether the base holds a word is one `git grep -w -F` at the base commit.
  - The report lists each line moved (`followed:`), and the fridge count still counts the rest.
- **A call waits for what it calls.** A line a selector reaches can still name a new
  identifier that a later slice defines: a one-line call into a later quality's code, placed
  inside an earlier quality's handler. That line moves to the latest slice defining any new
  identifier it names, so the earlier slice still builds.
  - A line defines the word after `fn`, `struct`, `enum`, `trait`, `type`, `const`, `static`,
    `mod`, `function`, `class`, `interface` or `TABLE`. When several slices define one word,
    the first in stack order counts. A line never moves for a word it defines itself.
  - This is syntax only: no build and no type check. A moved line can leave the earlier slice
    using a binding the line made, and then that slice fails its own CI. The `followed:` lines
    in the report are where to look.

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

The [fixture](../crates/cake-core/tests/fixtures/clax-pay-pathless.jsonl)
keeps the registry's pay names, including its groups, and uses kind selectors
for every token. On the cake-box, compare the registries in the Clax checkout
from base `b652fbbd` to wip `5de71a49`. The comparison prints changed lines
that only one registry reaches. See [`cake names compare`](reference.md#names-registry).

### Not yet pathless

The fixture uses the closest available kind when it can identify the operation,
test, or component. Some legacy Markdown quotes reach the same lines under
multiple names. The fixture assigns the pack rows to `pay.pack-catalog`, the
payments rows to `pay.admin-payments`, and the purchase and confirmation rows
to `pay.purchase-routes`. The store section, including its flags paragraph,
belongs to `pay.bought-credits`. These legacy spans have remaining gaps.

| Name | Files and spans with gaps |
|---|---|
| `pay.bought-credits` | Shared configuration and audit prose in `docs/contract.md`, audit macro entries in `crates/clax-core/src/audit/mod.rs`, the standalone SQL text in `crates/clax-store/src/credits.rs`, and the module declaration in `crates/clax-server/tests/integration.rs`. |
| `pay.purchase-routes` | The Settings row with a shared empty first cell in `docs/usage.md`, `web/playwright.demo.config.ts` and `web/shell/src/purchase-states-cases.json`. Shared imports in `crates/clax-server/src/router.rs`, guard entries in `crates/clax-server/src/routes/guards.rs`, and isolated comments or assertions in the route and feedback files. |
| `pay.stripe-webhook` | The adjacent container route captured by the old quote in `docs/contract.md`, and guard entries in `crates/clax-server/src/routes/guards.rs`. |
| `pay.usage-banner` | `web/shell/index.html`, shared imports, type and constant spans in `web/shell/src/api.ts`, `web/shell/src/bot/meter.ts`, `web/shell/src/bot/send.svelte.ts`, `web/shell/src/settings/screens.ts` and `web/shell/src/view/send-menu.ts`, and the screen registration in `web/shell/src/settings/Settings.svelte`. |
| `pay.admin-payments`, `pay.pack-catalog` | Shared configuration prose in `docs/contract.md`, documentation lines in `crates/clax-server/src/routes/admin.rs`, and guard entries in `crates/clax-server/src/routes/guards.rs`. The Admin Usage section, constant and client type spans in `web/shell/src/bot/AdminUsage.svelte`, `web/shell/src/bot/admin.test.ts` and `web/shell/src/bot/api-payments.ts`. |
| `pay.migrations` | Standalone numbering comments and the migration-mark iteration in `crates/clax-store/src/migrations.rs`. |
| `pay.usage-page` | `web/shell/src/usage-seed-cases.json`, type and constant spans and shared imports in `web/shell/src/bot/{api,model,model.test,pages.test}.ts`, and target declarations in `bazel/workspace.bzl`. |
| `pay.stripe-checkout` | Shared settings prose in `docs/contract.md` and `docs/usage.md`, `crates/clax-http/{BUILD.bazel,src/payments/checkout.session.json}`, `crates/clax-worker/{BUILD.bazel,package.json,stripe-checkout-sessions.json,wrangler.jsonc}` and `scripts/worker-checks.sh`. Guard entries, the Rust payment-provider type alias and validation excerpts. |

## Build order

Each step is its own small ready PR:

1. This note.
2. **Built.** Selector schema and Rust kinds (`fn`, `struct`, `enum`, `trait`, `const`, `impl`,
   `test`), with the freeze check, ambiguity, and match records in the plan hash.
3. **Built.** SQL: `table` and `migration` through `sqlparser`, in `.sql` files and Rust
   strings.
4. **Built.** TS and JS `fn` and `test`, TSX and Svelte `component`, Rust Axum `route`, and GitHub `workflow`.
5. **Built.** The clax `pay.*` fixture and cutting from matches. Acceptance runs on the cake-box.
6. Drift report at freeze.
7. Remove `file`, `quote` and path-bearing `tree-sitter` selectors from the
   registry.
