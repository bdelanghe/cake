# cake + qualifier: a slice proves records (TDD)

This is a convention. No code enforces it yet. It comes from Bobby, 2026-10-29
(~/.lobby/ops/decisions/CAKE-QUALIFIER-TDD-2026-10-29.md).

**Red.** Before writing code, record what must become true: `qualifier record blocker|concern <path>:<start>:<end>`. Record it
against the *base* text, meaning main's lines as they are now, so its span hash is the red. A record written after the fix (on
the wip, against the fixed lines) hashes the green and can never show the slice touched it.

**Link.** A slice's `proves` lists the ids (≥8 hex) of the records it closes, before any `claim → test` lines:
`proves = ["ef0a2a8b", "the kinds page agrees → claims::kind_is_v1_1_0"]`. `.qual` never rides in a slice: it stays in
`[fridge] never` and goes to main directly, by union merge.

**Gate (green).** For each slice tree, with `F` = the slice's paths and `P` = its claimed ids:
1. no open `blocker` on `F` except those in `P`;
2. no `status:needs-decision` thread on `F`;
3. every record in `P` is `drifted` or `missing` in the slice tree, meaning the slice touched its lines.

Touched is not fixed. Whether it is fixed stays with a human, or an agent with evidence, under qualifier's close authority.

```sh
qualifier threads --kind blocker --format json $F | jq -e --arg p "$P" '[.[]|select(.open)|.root.id[0:8]|select(. as $i|($p|split(" ")|index($i))|not)]|length==0' >/dev/null && qualifier threads --status needs-decision --format json $F | jq -e 'length==0' >/dev/null && for id in $P; do r=$(qualifier threads --format json "$id" | jq -r '.[0].root|"\(.subject):\(.body.span.start.line):\(.body.span.end.line)"'); qualifier review --format json | jq -e --arg l "$r" 'any(.[];.location==$l and .status!="fresh")' >/dev/null || { echo "$id: not touched"; false; }; done
```

**Close.** At `cake sync --apply`, for each landed slice and each id in its `proves`, run
`qualifier resolve <id> --reason fixed --ref git:<landed sha>`, committed straight to main. A landed slice whose records are
still open shows in the next `sync` dry run.

**Measure.** Over a series, compare:
- the records resolved `--reason fixed` with a `--ref` to the slice that claimed them;
- the records that drifted with no resolve.

If the second number is not small, the gate is theater.

Baseline, toolpath wip/bdelanghe 95ffa62, 2026-10-29:
- 15 closed threads, 13 of them `reason:fixed`, 0 with a `--ref`. The landing slice is named only in prose ("Fixed by pr/60").
- 0 drifted, because every span was recorded on the wip.
- Run by hand over tp-plan8, the gate (1 and 2) refuses only pr/14-claims-audit: blocker ef0a2a8b on RFC.md:303. That record
  says it closes when #369 lands, so pr/14 should list it in `proves`, which is why rule 1 exempts claimed ids. Its span was
  recorded on the wip, so rule 3 cannot see the touch.
