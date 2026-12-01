// design/gen-tokens.ts: the one generator for design/tokens.css from design/tokens.json.
//
// tokens.json is the single source of truth (W3C Design Tokens Community Group format: $value,
// $type, $description). This script renders it to tokens.css: a `:root` block (light values, the
// six layer colours, the dimensions, shadow and font family), a `prefers-color-scheme: dark`
// block guarded so an explicit `data-theme="light"` wins over the OS, and an explicit
// `[data-theme="dark"]` override for a manual theme switch (Storybook's).
//
// Usage: `bun design/gen-tokens.ts` (or `node` — no Bun-only API is used) writes tokens.css next
// to tokens.json. `--check` instead compares the generated text against the file on disk and
// exits 1 if they differ, without writing anything (the drift gate; see gen-tokens.test.ts).
//
// Runs under bun or node: only `node:fs` and `node:path` are used, so Storybook's Tokens page
// (built with Vite under node) can import `flatten()` and `render()` from this same file instead
// of re-reading tokens.json itself.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const dir = dirname(fileURLToPath(import.meta.url));
export const TOKENS_JSON = join(dir, "tokens.json");
export const TOKENS_CSS = join(dir, "tokens.css");

type ColorToken = { $type: "color"; $value: string; $description?: string };
type DimensionToken = { $type: "dimension"; $value: string; $description?: string };
type FontFamilyToken = { $type: "fontFamily"; $value: string[]; $description?: string };
type ShadowToken = {
  $type: "shadow";
  $value: { offsetX: string; offsetY: string; blur: string; spread: string; color: string };
  $description?: string;
};

export interface Tokens {
  color: {
    light: Record<string, ColorToken>;
    dark: Record<string, ColorToken>;
    layer: Record<string, ColorToken>;
  };
  dimension: Record<string, DimensionToken>;
  shadow: Record<string, ShadowToken>;
  fontFamily: Record<string, FontFamilyToken>;
}

export function loadTokens(path = TOKENS_JSON): Tokens {
  return JSON.parse(readFileSync(path, "utf8"));
}

/** A token group (color.light, color.layer, ...) may carry its own "$description" alongside its
 * tokens (documenting the group, not a token). Entries, with those `$`-prefixed group keys left
 * out. */
function tokenEntries<T>(group: Record<string, T>): [string, T][] {
  return Object.entries(group).filter(([k]) => !k.startsWith("$"));
}

/** An alias like "{color.light.ink}" resolves to the CSS custom property of its last segment
 * ("--ink"), never to the literal colour: a shadow that names ink must track ink through both
 * themes, not freeze at whichever value it had when tokens.json was read. */
function resolveAlias(value: string): string {
  const m = value.match(/^\{([^}]+)\}$/);
  if (!m) return value;
  const segs = m[1].split(".");
  return `var(--${segs[segs.length - 1]})`;
}

// CSS generic font keywords are never quoted; every other family name is, even a one-word one
// (matching ui.rs's original literal: ui-rounded and system-ui bare, "Nunito" quoted).
const GENERIC_FONT_KEYWORDS = new Set(["ui-rounded", "system-ui", "sans-serif", "serif", "monospace", "cursive", "fantasy"]);

function fontFamilyValue(families: string[]): string {
  return families.map((f) => (GENERIC_FONT_KEYWORDS.has(f) ? f : `"${f}"`)).join(",");
}

function shadowValue(s: ShadowToken["$value"]): string {
  return `${s.offsetX} ${s.offsetY} ${s.blur} ${resolveAlias(s.color)}`;
}

/** One flat list of every token, for Storybook's Tokens table: name, the CSS variable it
 * generates, its light and dark value (dark is the same as light when a token has no dark
 * override — the six layer colours and bad-chip/on-layer), its description, and its $type (the
 * table's swatch is decorative; the value is always shown as text too). */
export interface FlatToken {
  name: string;
  cssVar: string;
  light: string;
  dark: string;
  description: string;
  type: string;
}

export function flatten(t: Tokens): FlatToken[] {
  const out: FlatToken[] = [];
  for (const [name, tok] of tokenEntries(t.color.light)) {
    const d = t.color.dark[name];
    out.push({
      name: `color.light.${name}` === `color.${name}` ? name : name,
      cssVar: name,
      light: tok.$value,
      dark: d ? d.$value : tok.$value,
      description: tok.$description ?? "",
      type: "color",
    });
  }
  for (const [name, tok] of tokenEntries(t.color.layer)) {
    out.push({ name, cssVar: name, light: tok.$value, dark: tok.$value, description: tok.$description ?? "", type: "color" });
  }
  for (const [name, tok] of tokenEntries(t.dimension)) {
    out.push({ name, cssVar: name, light: tok.$value, dark: tok.$value, description: tok.$description ?? "", type: "dimension" });
  }
  for (const [name, tok] of tokenEntries(t.shadow)) {
    const v = shadowValue(tok.$value);
    out.push({ name, cssVar: name, light: v, dark: v, description: tok.$description ?? "", type: "shadow" });
  }
  for (const [name, tok] of tokenEntries(t.fontFamily)) {
    const v = fontFamilyValue(tok.$value);
    out.push({ name, cssVar: name, light: v, dark: v, description: tok.$description ?? "", type: "fontFamily" });
  }
  return out;
}

/** Renders tokens.css: byte for byte what this script writes, so the drift test can call it
 * directly instead of shelling back out to itself. */
export function render(t: Tokens): string {
  const root: string[] = [];
  for (const [name, tok] of tokenEntries(t.color.light)) root.push(`--${name}:${tok.$value}`);
  for (const [name, tok] of tokenEntries(t.color.layer)) root.push(`--${name}:${tok.$value}`);
  for (const [name, tok] of tokenEntries(t.dimension)) root.push(`--${name}:${tok.$value}`);
  for (const [name, tok] of tokenEntries(t.shadow)) root.push(`--${name}:${shadowValue(tok.$value)}`);
  for (const [name, tok] of tokenEntries(t.fontFamily)) root.push(`--${name}:${fontFamilyValue(tok.$value)}`);

  const dark: string[] = [];
  for (const [name, tok] of tokenEntries(t.color.dark)) dark.push(`--${name}:${tok.$value}`);

  return (
    "/* GENERATED by design/gen-tokens.ts from design/tokens.json. Do not hand-edit: edit\n" +
    " * tokens.json and run `bun design/gen-tokens.ts` (or `node design/gen-tokens.ts`). */\n" +
    `:root{${root.join(";")}}\n` +
    `@media (prefers-color-scheme:dark){:root:not([data-theme="light"]){${dark.join(";")}}}\n` +
    `:root[data-theme="dark"]{${dark.join(";")}}\n`
  );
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

// Only run when invoked directly (bun/node design/gen-tokens.ts), not when imported by Storybook.
const isMain = process.argv[1] && import.meta.url === `file://${process.argv[1]}`;
if (isMain) main();
