#!/usr/bin/env bash
# design/build.sh: one command, from a clean checkout, to a servable static Storybook build at
# design/storybook-static/, with relative asset URLs so it works mounted at any base path
# (https://design.tail556f5b.ts.net/cake/ — see design/README.md for where it is hosted).
#
# Order: verify design/tokens.css still matches design/tokens.json (fails loudly if not — this
# step never regenerates it, so a stale committed tokens.css cannot slip through and quietly
# show Storybook tokens the committed cake binary does not have); build the cake binary and run
# `cake ui parts` so every component fragment comes from cake's own renderer, never retyped;
# generate Storybook stories from the parts index; `storybook build`.
#
# Uses whatever of bun/node/npm/cargo is already on PATH, else `nix shell` for the rest (this
# machine has only bun on PATH, no node/npm/cargo — see the task's own note on that).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
design_dir="$(pwd)"

echo "== verifying design/tokens.css matches design/tokens.json (the drift gate) =="
if command -v bun >/dev/null 2>&1; then
  bun gen-tokens.ts --check
  echo "== token drift test (bun test; outside \`cargo test\`, see gen-tokens.test.ts) =="
  bun test gen-tokens.test.ts
elif command -v node >/dev/null 2>&1; then
  node gen-tokens.ts --check
  echo "== token drift test skipped: bun not installed (gen-tokens.test.ts needs bun:test) ==" >&2
else
  nix shell nixpkgs#nodejs_22 --command node gen-tokens.ts --check
  echo "== token drift test skipped: bun not installed (gen-tokens.test.ts needs bun:test) ==" >&2
fi

echo "== cake ui parts (crates/cake/src/parts.rs; nice -n 10, -j2) =="
(
  cd "$design_dir/.."
  if command -v cargo >/dev/null 2>&1; then
    nice -n 10 cargo run -q -j2 -p cake -- ui parts --out "$design_dir/parts"
  else
    nix shell nixpkgs#cargo nixpkgs#rustc --command nice -n 10 cargo run -q -j2 -p cake -- ui parts --out "$design_dir/parts"
  fi
)

echo "== storybook: install, generate stories, build =="
(
  cd "$design_dir/storybook"
  if command -v npm >/dev/null 2>&1; then
    npm ci
    npm run build
  else
    nix shell nixpkgs#nodejs_22 --command npm ci
    nix shell nixpkgs#nodejs_22 --command npm run build
  fi
)

echo "== done: $design_dir/storybook-static =="
