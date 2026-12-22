# A PR is derived, never typed in the plan

cake derives every pull request it serves. The plan says which hunks go together. The records say what the change is for.

- **The title** is the first intent's summary. **The body** gives its quality and short pin, the changed paths, any intent checks, and the stack position. **Labels** still come from the slice's open claims (`cake_core::qual::render`).
- **Stack position** links neighboring open pull requests by number after a full `cake serve pr` and shows branch names where no PR number is known. Signed orders preserve the links they read when approving each slice.
- **The baked commit's message** is the first intent record's summary and detail (`cake_core::bake`).
- **A slice with no intent record** on its files is held and named. `serve pr` never sends it, and no commit message or plan text stands in for the record.

## What the plan may not carry

`Cut::load` refuses a plan with any of these keys on a slice, naming each slice and key:

| key | instead |
|-|-|
| `title` | the intent record's `summary` |
| `body`, `prose` | derived from the intents, diff stat, and stack position |
| `outcome` | the intent record's `summary` |
| `draft` | nothing: every PR opens ready |

The refusal covers every verb that resolves a plan: `ice`, `ice --check`, `list`, `show`, `bake`, `fix`, `move`, `toss`, `sync`, `serve pr`, `cake pr`, `cake watch` and `cake signed-serve`'s orders. Display-only readers (the UI, `standing`, `locate`) still read an old plan, so a page can show what to move.

These keys come next, in their own changes, once cake derives them:

- `[meta] branch` with `{n}`, and a slice's `head`, which the branch derived from the intent's `quality:<slug>` tag replaces: `quality:<slug>` becomes `quality/<slug>` (`pr/<slug>` on Empathic repositories). A derived plan already sets it.
- A hand-written slice `id` and `base`, which the `quality:<slug>` tag and the deps graph replace. An intent with no `quality:` tag refuses a derived cut: a slice is derived only from a qual.

## Moving an existing plan

clax, changeling and home must make this move before they take a cake with the refusal. Until then their plans fail to load.

1. For each slice, record its text as an intent on one of its files:

   ```sh
   qualifier record intent <file> "<the outcome or title>" --detail "check: <command>" --tag slice:<id>
   ```

   The `slice:<id>` tag ties the record to the slice even when the file is shared.
2. Delete `title`, `body`, `prose`, `outcome` and `draft` from every `[[slice]]`.
3. Run `cake ice --check`, then `cake serve pr --dry-run`. A slice named as held still has no intent record on its files.

A plan that is still pinned (`cake plate`) sees its PR bodies change once, because the body now comes from the records. Unpin, serve, and pin again.

## Typed words

A repository can ask for more: a title, a reason and a commit message that are checked before anything is sent. It asks with a file on its trunk, `cake/pr-text.toml`, that says exactly `record = "pr-words/v1"`. Without that file nothing changes. Land the file on main; a wip stood on main then has it. A wip that has the file before main does is held to it too, and so is one that deletes it, until the deletion lands.

- **The words** are a Qualifier record whose type is `idem:schema/bdelanghe/cake/pr-words/v1`, only in that short form: the full `https://idem.is` address is the schema's own `$id` (`cake_core::words`; the schema is `crates/cake-core/schema/pr-words-v1.json`): `change`, `scope`, `title`, `why`, optional `checks`, and `references`, the id of the intent they speak for. New words name the old in `supersedes`.
- **To write one:** `cake pr-words BODY.json --issuer URI --issuer-type human|ai` checks it and shows what it gives. Who wrote it has no default: a record without `issuer`, `issuer_type` or `created_at` holds its slice. It is a claim, not a proof; `--apply` adds the line to the `.qual` file that has the intent.
- **One object** is made from the words, the intent's summary, the stack position and the unticked boxes of the base's pull request template (`pull-request-v1.json`). The description, the slice's commit and the squash commit are views of it. `serve pr --dry-run` prints it in canonical JSON (sorted keys, no spaces) with that text's SHA-256; with `--json` they are `pull_request`, `pull_request_canonical` and `pull_request_sha256`. That hash is of the printed object, not of what GitHub is sent: approve with the plan's hash, `plan_sha256`.
- **Text is refused, never rewritten:** mentions, closing keywords, HTML, links, boxes, invisible characters, commit trailers, lines that read as cake's own, private paths and hosts, common secret shapes, credits to an AI tool, and the names in `agent_names`, a list at the top of the operator's targets file (`--targets`). With no such list every slice is held. The refusal names the rule and not the text; a record that does not fit the schema is told the field and the schema's rule. Labels such as `Trade-off:` and a type in a code span (`Vec<String>`) pass; `@media` does not, because in a commit message it mentions a person. The secret check is a net, not a guarantee: read the dry run.
- **A slice is held, with the reason on stderr,** when its words are missing, doubled or malformed, when a `.qual` line cannot be read, or when the template has a ticked box. `qualifier compact --snapshot` folds the intent away and leaves its words: record the intent again, then its words.
- **A held slice** is not plated, served or landed, and `bake --apply` writes no branch.
- **cake never ticks a box.** A person's tick is not a difference. When other text must change, the dry run says which ticks would be cleared, and the send needs `--expect-plan` with the hash the dry run printed.
- **A landing** stops when the title or description on GitHub was edited, or when the wip does not have the slice. If neither the wip nor its base asks for typed words, cake asks GitHub for `cake/pr-text.toml` on the trunk. If it is there, land from the slice's stood wip. If GitHub does not say, nothing lands: try again. The signing notice is added after the checked words; an approval note stays in the audit log.
- **The stack line** may name other pull requests than cake sent, because they change as the stack lands. Any other text in it is an edit.
- **An app's footer** (`<!-- NAME:footer -->` to the end) is not compared. One with a closing keyword before an issue number stops the landing.
- **The `cake` label** must exist in the repository. cake does not make it: a send without it stops before anything is sent.
- `cake watch` does not serve such a repository: a person serves each pull request.
- **This guards `cake land` only.** GitHub's own merge button, `land --prs` and `land --queue` do not read the words.

## Every qual is cited pinned

A derivation cites each qual it reads as a pair: the record's id and the full 40-hex id of the commit that wrote the record's line (`git blame` over the wip's `.qual` files; `cake_core::qual::read`). The pair is part of the render inputs (`Fields::inputs` hashes each record with its commit), and `serve pr --dry-run --json` lists each slice's pins beside its body. The body shows the first intent's record id, abbreviated to eight characters, and never the commit: amending the wip rewrites the commit that wrote a record, and a body that named it would change what an already signed order sends. A wip commit that leaves the record's line alone leaves its pin alone.

`serve pr` and `bake` refuse a derivation when a pin has no full commit id, or when that commit's `.qual` files hold no record with that id. The refusal names the pin. A pin is never re-resolved: if the record is edited or superseded later, the next derivation has a new pin, so new inputs.

Changeling's permalink for a pin is `/gh/{owner}/{repo}/qual/{id}@{sha}` (`qual::permalink`). Pages beside a PR can link directly to the full pin.
