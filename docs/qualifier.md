# cake + qualifier: a slice proves records (TDD)

This is a convention. No code enforces it yet. Sources:
- the design, from Bobby, 2026-10-29: ~/.lobby/ops/decisions/CAKE-QUALIFIER-TDD-2026-10-29.md;
- the qualifier side, from personal-qualifier-adoption-goal: ~/.lobby/ops/decisions/QUALIFIER-TDD-CONVENTIONS-2026-10-29.md.

That doc owns what a record, a claim and a close are. This one owns the gate.

**Red.** Before writing code, record what must become true, as a `blocker` or `concern` on `path:start:end`. The summary is the condition ("retry budget is bounded"), not the change. Record it against the *base*: qualifier hashes the working-tree file, so record in a worktree at the plan's base (`git worktree add <scratch> <base>`, `qualifier record …` there), then commit the `.qual` alone to main. A red recorded after the fix hashes the green, and the gate can never see it touched. New code with no lines yet: record on the spec or doc line that states it, or with no span.

**Link.** A slice's `proves` lists full 64-hex thread **origin** ids, before any `claim → test` lines. The origin stays the same when a root is superseded or re-anchored, and prefixes can become ambiguous. The live record is `qualifier threads <origin> --all --format json` → `.root.id`, `.root.body.span`, `.open`. `.qual` never rides in a slice: it stays in `[fridge] never` and lands on main on its own.

**Gate (green).** For each slice tree, with `F` = the slice's paths and `P` = its claimed origins:
1. no open `blocker` on `F`, except threads in `P`;
2. no `status:needs-decision` thread on `F`, and no exemption: a decision is Bobby's;
3. every record in `P` is `drifted` or `missing` in the slice tree. A `fresh` one fails with "claimed but untouched". One with no span is reported as "claimed, unchecked", never as a pass.

Touched is not fixed. Whether it is fixed stays with a human, or an agent with evidence, under qualifier's close authority.

```sh
qualifier threads --kind blocker --format json $F | jq -e --arg p "$P" '[.[]|select(.open)|.origin|select(. as $o|($p|split(" ")|index($o))|not)]|length==0' >/dev/null && qualifier threads --status needs-decision --format json $F | jq -e 'length==0' >/dev/null && for o in $P; do r=$(qualifier threads --all --format json "$o" | jq -r '.[0].root|if .body.span then "\(.subject):\(.body.span.start.line):\(.body.span.end.line)" else "" end'); [ -n "$r" ] || { echo "$o: claimed, unchecked"; continue; }; qualifier review --format json | jq -e --arg l "$r" 'any(.[];.location==$l and .status!="fresh")' >/dev/null || { echo "$o: claimed but untouched"; false; }; done
```

Rule 3 matches on `location` until home's qualifier pin carries `review --format json`'s `id`, which is on the fork branch `review-json-id`.

**Close.** At `cake sync --apply`, for each landed slice and each origin in its `proves`:
`qualifier resolve <live id> --reason fixed --ref git:<landed sha> --issuer-type tool`. The message cites the slice, the gate's drift line and the slice's test command, and the resolve is committed alone to main. cake never writes `wontfix`, `duplicate` or a decision. A claim that landed unfixed is reopened by its owner (qualifier's supersede rule).

**Measure.** Over a series, compare:
- the claimed records resolved with a `--ref` to their slice;
- the claimed records that drifted with no resolve;
- the reds recorded after their fix (`fresh` at the base).

If the last two are not small, the gate is theater.

Baseline, toolpath wip/bdelanghe 95ffa62, 2026-10-29:
- 15 closed threads, 13 of them `reason:fixed`, 0 with a `--ref`.
- All 238 spans were recorded on the wip, against fixed text.
- Over tp-plan8, rules 1 and 2 refuse only pr/14-claims-audit, on blocker ef0a2a8b (RFC.md:303). That is the record pr/14 should claim.

**Next, in code:**
- `cake red <kind> <loc> <msg>`: the worktree at the base, record, commit the `.qual` alone, remove the worktree. Built in cake#178; it commits locally and never pushes, and landing that commit waits on the path rule below.
- The gate gets `CAKE_SLICE_FILES` and `CAKE_PROVES` in its environment.
- `cake sync --apply` writes the resolves.
- A path rule, for Bobby to sign, that lets a `*.qual`-only commit (union-merged, parsing under `qualifier review`) land on a protected bdelanghe main.
