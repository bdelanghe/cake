# Slices from a flake: the cut as a pure function of pinned inputs

Status: design, proof of concept in progress. Source: Bobby, 2026-12-15. This builds on
[selectors.md](selectors.md) and [qualifier.md](qualifier.md). The live page is
Clax page ap1jpwsnmk61, "Cake: slices from a flake".

## Aim

Every PR cake opens is a pure function of four pinned inputs:
- the wip commit;
- the base commit;
- the cake version;
- the quality records and selectors read from that wip commit.

The same inputs always give the same slices. Nothing is typed by hand, nothing can be
unpinned, and each slice stands on its own.

## Shape

- Nix is only for cutting: tidy, the cut, the coverage check and the refusals.
  The repository's own build and tests run outside Nix, as the repository runs
  them (clax: Bazel, through `scripts/affected-tests.sh`). No output of the
  generated flake builds or tests the repository's code.
- Cake, in Rust, generates the flake. Hand-written Nix is limited to cake's own
  packaging flake.
- Cake drives Nix in-process, through the Nix C API, behind one trait:
  `lock`, `eval`, `realise`.
  - The in-process backend is the only runtime implementation. It uses the
    bindings devenv 2.0 pins (nixops4/nix-bindings-rust or Cachix's fork),
    pinned by rev.
  - A CLI implementation exists only for differential tests and is never a
    runtime fallback.
- The generated flake uses only plain, long-standing flake features: `flake = false`
  inputs, `packages`, `apps` and `checks`. It evaluates the same on upstream Nix,
  Determinate and Lix.
- Its outputs:
  - **`packages.cut` and `packages.slice-<quality>`** (pure, sandboxed): built from
    the pinned wip and base. Cake's Rust take resolves the selectors, refuses empty
    or overlapping selectors, and outputs the plan, the fridge and one patch per
    slice.
  - **`apps.cut`** (the only impure step): cake from the same flake, with jj-lib
    the only engine touching the repo. It applies the built patches as slice commits
    and branches, and decides nothing.
  - **`checks.slice-<quality>`**: one `flake = false` input per slice commit, by
    `ref` plus `rev`. `nix flake check` checks the cut's own invariants on each
    slice tree (it is what the cut says, it stands on the slices below it); it
    does not build or test the repository's code, which runs outside Nix.
- Cake opens or updates PRs only for slices that pass.
- The generated flake lives outside the cut repository's tree, so it never shows up
  as a change in a slice.
- There are no plan files. `cake/live/pr.toml` is gone, and cake refuses a
  repository that still has one.

## Pins

A permalink is a record id plus a commit SHA. Cake keeps each pinned commit
reachable with `refs/cake/pins/<full-sha>` on origin, so a rebase or squash merge
never drops it. Cake creates the ref before using a pin, refuses without it, and
never deletes it.

`flake.lock` records each input's rev and narHash, so the lock file is the pin.
Re-cutting means relocking wip to a new pinned SHA.

As of 2026-12-15, our own home pre-push hook refuses `refs/cake/pins/*` to Empathic
repositories. A home change that allows pin creates only is going to Bobby as a sign.

Nix does not enforce the pin ref. A flake input naming `ref=refs/cake/pins/<sha>&rev=<sha>`
locks even when no such ref exists: Nix finds the rev through another ref and writes
the missing ref into `flake.lock` (POC step 3, Nix 2.35.2). Cake is the enforcer: it
checks each pin ref exists on origin before it writes the flake and again after locking.

## Qual as derivation

A slice is a derivation of one pinned qual. The qual is its input, `id@sha`: a
quality record read from the pinned wip commit. The slice's branch, title,
check and permalink come from that qual. The cut resolves its named selectors
against the pinned wip commit to find its hunks.
Pay, for example, has four quals: stripe-only, grant-once, usage-visible and
admin-read-only. Each one is a slice. Migrations-first is not a qual: it is a
rule for ordering slices in the plan.

- **facto indexes, the commit decides.** facto may index the quals as the graph
  `quals`: `Quality -hasToken-> Token -normalizesTo-> Concept` and
  `Quality -about-> Name`, where each Name is a selector name, carried as
  `ref = <owner>/<repo>@<sha>:.qualifier-names.json#<name>`. facto points at the
  code, and the code never points at facto. The slice build never reads facto:
  it reads the quals from the pinned wip commit and resolves names using the
  registry. The same inputs then give the same slices.
- **A selector, never the selection.** A qual refers to its selector by name
  (`.qualifier-names.json#<name>`), never to what the selector matched. The
  selection (the matched hunks, spans and `path:line`s) exists only as an output
  of the cut, in `packages.cut` and the slice patches. It never goes into a qual,
  or into facto as part of one.
- **No URLs.** A qual or a slice never holds an `https://idem.is` or
  `https://facto.ipso.is` URL.
- **Branch name.** A slice's branch is its quality tag with each `:` turned into
  `/`, and nothing else changed.
- **Concepts, later.** Normalized concepts will let quals that share a concept
  collapse into one slice. For now, cake only records each qual's concept key: its
  tokens, normalized and sorted.
- **Cake's own quals.** Cake qualifies itself the same way: the goal "a user's
  cut is a derivation of pinned quals" and one quality per facet are in `.qual`,
  about the `cut.*` names in `.qualifier-names.json`. Each names its checks, and
  a facet with no test yet says `gap`.
- **What qualifier does not have yet.** qualifier has no selectors and no
  `.qualifier-names.json`; those live in cake. Its records anchor to spans with
  content hashes, so a quality record is written with a name as its subject and
  no span.

Cake reads the target registry from `$CAKE_NAMES_DIR/<owner>/<repo>.jsonl`.
The default directory is `~/.local/state/cake/names`. If the target is unknown
or its file is absent, Cake reads the wip commit's `.qualifier-names.json`.
A derived plan records the sha256 of the registry text it read as
`[meta] names_sha256`, so editing the registry changes the plan and its hash.
`cake names jsonl <file>` converts that legacy file to one JSON object per
line. Groups carry a dotted `name` and `description`. Tokens also carry
their selector list in `value` and retain their `type` when present. Append a
replacement with `supersedes` set to the earlier name. To retire a name, append
a replacement with `"retired": true` and `"value": []`. Qual refs keep their
`.qualifier-names.json#<name>` spelling, and served slices omit the registry.

## Invariants

Names: the **batter** is the source, the one commit everything is mixed into (today
the branch `wip/<owner>`); the **base** is the target it stands on, origin's default
branch. Slices are cut from the batter; what no selector reaches is the fridge.

Notation, for one target:

- `M` is origin's default branch head, read at the moment of the check.
- `W` is origin's wip head (`wip/<owner>`); `W'` is the local wip head.
- `W₀` is the wip head `W` replaced; `K` is the backup ref that keeps it.
- `T(c)` is commit `c`'s tree; `P(c)` is its parent list; `sig(c)` is its
  `gpgsig` header, or none.
- `pin(c)` is the ref `refs/cake/pins/<full sha of c>` on origin.
- `L` is the lock: each input's `(ref, rev, narHash)` in `flake.lock`.
- `S₁ … Sₙ` are the slices; `H(Sᵢ)` is the set of hunks slice `i` takes;
  `H(W)` is every hunk of `W` against `M`; `F` is the fridge.

Must be equal:

| # | Invariant | Checked by |
|---|---|---|
| E1 | `W' = W` | stand, before and after every push |
| E2 | `P(W) = [M]` | `checks.wip-on-base`; signed-serve before a stand-push; home pre-push hook |
| E3 | `T(W) = T(W₀)` when `W` replaces `W₀` by a flatten | signed-serve before a stand-push |
| E4 | `sig(W) = none` | signed-serve before a stand-push |
| E5 | `K = W₀` | signed-serve, before it moves `W` |
| E6 | for each input `x` in `L`: `pin(x.rev)` exists and `x.ref = pin(x.rev)` | cake, before writing the flake and after locking |
| E7 | `H(S₁) ∪ … ∪ H(Sₙ) ∪ F = H(W)` | the cut: every hunk goes to exactly one slice or the fridge |

Must be different:

| # | Invariant | Checked by |
|---|---|---|
| D1 | `T(W) ≠ T(M)` | the cut: a wip with no change has nothing to cut |
| D2 | `W ≠ M` | follows from E2 |
| D3 | `W ≠ W₀` while `T(W) = T(W₀)` after a flatten | signed-serve: the history changed, the content did not |
| D4 | `K ≠ W` after a replace | signed-serve |
| D5 | the pushed branch `≠` the default branch | stand-push refuses a trunk |
| D6 | `H(Sᵢ) ≠ ∅` for every `i` | the cut: an empty selector fails it |
| D7 | `H(Sᵢ) ∩ H(Sⱼ) = ∅` for every `i ≠ j` | the cut: overlapping selectors fail it |
| D8 | `pin(a) ≠ pin(b)` for `a ≠ b`, and a pin never moves | home pre-push hook: create only, never update or delete |

Three operations own them; each is its own step:

- **Integrate** (absorb branches into the wip and squash it to one commit): E3, E4,
  E5, D3, D4. The content is kept, the history changes, the old tip is backed up.
- **Stand** (keep the one wip commit on the current default branch, and push it):
  E1, E2, D2, D5.
- **Cut** (derive slices from the stood wip): E6, E7, D1, D6, D7, D8.

Integrate runs before stand, and stand before cut; each refuses unless the
previous one's invariants hold.

Which are pure Nix checks. A flake check sees only the locked inputs (trees, revs and
the metadata the generator embeds), never refs or origin's state now. So:

- `checks.wip-on-base` covers E2, E4 and D2. It rebuilds `W` from `T(W)`, the single
  parent `M` and `W`'s author, committer and message, with no signature, and the
  commit id must equal the locked `W`. A signature would change the id, so a match
  also proves `sig(W) = none`.
- `checks.flatten-keeps-tree` covers E3 and D3, given `W₀` as a third locked input
  (`prev`, pinned like the others): `T(W) = T(W₀)` and `W ≠ W₀`.
- `checks.wip-changes-something` covers D1: `T(W) ≠ T(M)`.
- `checks.coverage` covers E7, D6 and D7. It resolves every selector over `T(W)`
  against `T(M)`, fails on an empty selector or an overlap, and checks that slices
  plus fridge equal `H(W)`.
- E1, E5, D4, D5, E6 and D8 are about refs and origin at a moment. Nix cannot see
  them (step 3 showed it does not even enforce the pin ref). Cake checks them in
  its impure steps (`apps.cut`, stand, signed-serve) and the home hook checks D8.

Every check reads origin at the moment it runs; a value read earlier is a lease, never
the state. A failed invariant sends nothing and names the invariant, the commits and,
for E7, D6 and D7, the selector, file and lines.

As of 2026-12-15 on empathic/clax: `M = b652fbbd`, `W = W' = e17fe10d`,
`W₀ = c51983f5`, `K = backup/wip-20261215-192702`, `T(W) = T(W₀) = 787097a4`,
`T(M) = 02253e23`. E1–E5 and D1–D5 hold. E6 waits on pins on origin (home#2390);
E7, D6 and D7 held on the pay selectors (257 of 257 pay hunks, 0 overlaps).

## Concerns

| Concern | Here | Maps to |
|---|---|---|
| who | Subjects: cake running `apps.cut`, which pushes as bdelanghe; each qual's issuer (`urn:lobby:seat:<title>`); Bobby, whose Key signs the land. | OIDC/JWKS; the Metabox `issuer` |
| can | Operations: lock, eval and realise (the Nix trait); compute the cut (pure); apply (impure); check a slice. The Interface is the flake's outputs. The Schemas are Metabox records, selector files and `flake.lock`. | Flake output schema; the Metabox SPEC |
| may | Apply may write only slice branches and `refs/cake/pins/*`. It never writes main and never deletes a pin. PRs open only for passing slices. A land needs Bobby's signature. | GitHub rulesets now; Cedar later |
| did | The Activity `cut` is performedBy cake. It used wip@sha, base@sha, the records, the selectors and the cake derivation. It generated the slice patches, the commits and `flake.lock`. | W3C PROV; an in-toto attestation per cut |

## Facets

| Facet | Means |
|---|---|
| Pinned | Every input is locked by rev and narHash, through a pin ref that is never dropped. |
| Reproducible | The same inputs give the same out paths on any machine, and a regenerated flake is byte-identical. |
| Exclusive | Every hunk lands in exactly one slice or the fridge. An empty selector, or two overlapping selectors, fail the cut. |
| Standalone | Each slice tree builds and checks on its own. In a stack, that tree includes the slices below it. |
| Derived | There is no plan file and no typed PR field. |
| In-process | Cake runs no `nix` subprocess at runtime. |
| Portable | The flake uses only plain flake features. |
| Legible | A failure names the selector, file and lines, and the fridge is listed. |

## What we should see if it works

1. Two builds of `packages.cut`, on the Mac and on phobos, give the same out path.
2. The fixtures behave: an empty selector fails, overlapping selectors fail, and the
   clean case passes.
3. A clax take-money dry run yields:
   - slice 1 (the goal, claims and names);
   - eight quality slices;
   - a short, named fridge, with no hunk claimed twice.
4. `nix flake check` is green per slice, and PRs open with fully derived titles and
   bodies.
5. After wip is rebased, every permalink still resolves through its pin ref.
6. A re-cut after wip moves changes only `flake.lock` and the slices whose code changed.
7. No repository has a `pr.toml`, and cake runs no `nix` subprocess outside tests.

## What would make us change course

The thresholds marked "proposed" are open to change.

| Signal | Move |
|---|---|
| The C API bindings can't lock or write `flake.lock`, or break against the installed Nix more than once a quarter (proposed). | Swap the trait's backend for the Nix CLI. The trait keeps this a one-file change. |
| The same inputs give different out paths, and the cause can't be removed. | The cut stops being a derivation. Pin by content hash in cake.lock instead. |
| Selectors reach under ~80% of a goal's hunks after honest work (proposed). | The selector model is wrong for this code. Add the path or symbol engine, or return to span-anchored records. |
| Many slices fail to stand alone because qualities cross-cut. | Cut a dependency-ordered stack, or merge the qualities. |
| Checking clax's slices takes over ~30 minutes on the build box (proposed). | Per-slice caching, a remote builder, or checks only on CI. |
| Empathic refuses the pin refs. | Keep pins in a bdelanghe mirror. |
| Upstream Nix, Determinate and Lix diverge, and the flake breaks on one. | Pick one Nix and pin it. |
| Several of these happen at once, and a Rust-native Nix (snix) has matured. | Leave Nix. |

## Proof of concept

Cake doesn't have to do all of this yet. On a scratch repository with two
qualities, each step runs and reports its result, and the next step waits for a go.
Hand-written glue is fine where cake doesn't have the step yet.

1. **Inputs:** base and wip commits, with wip pinned by `refs/cake/pins/<sha>`.
2. **Generate:** Rust writes `flake.nix`.
3. **Lock:** `flake.lock` holds the rev and narHash per input, and an unpinned input
   is refused.
4. **Compute:** `packages.cut` produces the plan, the fridge and one patch per slice.
5. **Refuse:** an empty selector fails, and overlapping selectors fail.
6. **Reproduce:** a second build gives the same out path.
7. **Apply:** `nix run .#cut` makes the slice commits and branches through jj-lib.
8. **Check:** each slice builds on its own.
