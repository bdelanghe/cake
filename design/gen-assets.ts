// design/gen-assets.ts: renders cake's drawn brand files (the mark and the wordmarks, light and
// dark, and the sticker art: state marks, icons, mascot, tagline, verbs) from design/assets-src/ into assets/. A template names every colour as {{token}}; the hex
// comes from design/tokens.json in the file's theme, so a palette change reaches the mark, the
// README wordmarks and the shop wordmark served by ui.rs together. The list of files and the
// rendering itself live in design/tokens-lib.ts (ASSETS, renderAsset).
//
// Usage: `bun design/gen-assets.ts` writes the files. `--check` compares instead and exits 1 on
// any difference, writing nothing (the drift gate; see gen-tokens.test.ts).
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { ASSETS, renderAsset } from "./tokens-lib.ts";
import { loadTokens } from "./gen-tokens.ts";

const dir = dirname(fileURLToPath(import.meta.url));
export const ASSETS_SRC = join(dir, "assets-src");
export const ASSETS_OUT = join(dir, "..", "assets");

/** Every brand file as it should be on disk: its path under assets/ and its text. */
export function renderAll(): { out: string; text: string }[] {
  const t = loadTokens();
  return ASSETS.map((a) => ({
    out: join(ASSETS_OUT, a.out),
    text: renderAsset(t, readFileSync(join(ASSETS_SRC, a.template), "utf8"), a.theme),
  }));
}

if (import.meta.main) {
  const check = process.argv.includes("--check");
  let drift = 0;
  for (const { out, text } of renderAll()) {
    if (!check) { writeFileSync(out, text); continue; }
    if (readFileSync(out, "utf8") !== text) { console.error(`${out} differs from its template and tokens.json`); drift++; }
  }
  if (drift) process.exit(1);
  console.log(check ? "the drawn files match their templates and tokens.json" : "wrote the drawn files into assets/");
}
