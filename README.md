# cake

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

Not yet: `serve pr|pop` (`serve pr --test` is the optional local test run; `serve pop <slice> [--remote] [--reroot]` replaces serve subtree), `consume <pop>` (brings a pop back), `stand`, `torte`. There are no pop export/import verbs.
There is no `taste`: CI on each stacked PR covers it. See toolpath pr/112.
