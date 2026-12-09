// design/gen-tokens.ts: the CLI generator for design/tokens.css from design/tokens.json. The
// actual rendering logic (pure, no file I/O) lives in design/tokens-lib.ts, re-exported here, so
// this file's only job beyond the CLI is reading tokens.json and writing tokens.css.
//
// tokens.json is the single source of truth (W3C Design Tokens Community Group format: $value,
// $type, $description). This script renders it to tokens.css: a `:root` block (the light
// value of every colour with a meaning, the dimensions, shadow and font family; the palette those
// colours are picked from is not written, so nothing can use a paint directly), a
// `prefers-color-scheme: dark` block guarded so an explicit `data-theme="light"` wins over the OS, and an explicit
// `[data-theme="dark"]` override for a manual theme switch (Storybook's).
//
// Usage: `bun design/gen-tokens.ts` (or `node` — no Bun-only API is used) writes tokens.css next
// to tokens.json. `--check` instead compares the generated text against the file on disk and
// exits 1 if they differ, without writing anything (the drift gate; see gen-tokens.test.ts).
import { readFileSync, realpathSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import type { Tokens } from "./tokens-lib.ts";
import { render } from "./tokens-lib.ts";

export type { FlatToken, Tokens } from "./tokens-lib.ts";
export { flatten, render } from "./tokens-lib.ts";

const dir = dirname(fileURLToPath(import.meta.url));
export const TOKENS_JSON = join(dir, "tokens.json");
export const TOKENS_CSS = join(dir, "tokens.css");

export function loadTokens(path: string = TOKENS_JSON): Tokens {
  return JSON.parse(readFileSync(path, "utf8"));
}

function main() {
  const check = process.argv.includes("--check");
  const t = loadTokens();
  const css = render(t);
  if (check) {
    let disk = "";
    try {
      disk = readFileSync(TOKENS_CSS, "utf8");
    } catch {
      console.error(`${TOKENS_CSS}: missing (run without --check to generate it)`);
      process.exit(1);
    }
    if (disk !== css) {
      console.error(`${TOKENS_CSS} does not match what tokens.json generates — run: bun design/gen-tokens.ts`);
      process.exit(1);
    }
    console.log("tokens.css matches tokens.json");
    return;
  }
  writeFileSync(TOKENS_CSS, css);
  console.log(`wrote ${TOKENS_CSS}`);
}

// Only run when invoked directly (bun/node design/gen-tokens.ts), not when imported by
// Storybook. Resolved through realpathSync so a symlinked invocation (argv[1] a symlink to this
// file) still matches import.meta.url, which Node/bun always report as the real path.
function isMain(): boolean {
  if (!process.argv[1]) return false;
  try {
    return import.meta.url === `file://${realpathSync(process.argv[1])}`;
  } catch {
    return false;
  }
}
if (isMain()) main();
