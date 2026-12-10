// design/tokens-lib.ts: pure functions over a parsed Tokens object — no file I/O, no Node-only
// import (`node:fs`, `node:path`, ...). design/gen-tokens.ts (the CLI generator, run under bun or
// node) wraps this with file reading/writing; design/storybook's Tokens and Mark doc pages import
// this file directly in the browser bundle (Vite can bundle plain, I/O-free TypeScript for the
// browser; it cannot bundle `node:fs` for it — that split is the whole reason this file exists
// separately from gen-tokens.ts).

export type ColorToken = { $type: "color"; $value: string; $description?: string };
export type DimensionToken = { $type: "dimension"; $value: string; $description?: string };
export type FontFamilyToken = { $type: "fontFamily"; $value: string[]; $description?: string };
export type ShadowToken = {
  $type: "shadow";
  $value: { offsetX: string; offsetY: string; blur: string; spread: string; color: string };
  $description?: string;
};

export type DurationToken = { $type: "duration"; $value: string; $description?: string };
export type CubicBezierToken = { $type: "cubicBezier"; $value: [number, number, number, number]; $description?: string };
/** Not a DTCG type (DTCG has no angle yet): cake's own, a CSS angle such as "6deg". */
export type AngleToken = { $type: "angle"; $value: string; $description?: string };
export type NumberToken = { $type: "number"; $value: number; $description?: string };

export interface Tokens {
  color: {
    light: Record<string, ColorToken>;
    dark: Record<string, ColorToken>;
    layer: Record<string, ColorToken>;
    mascot: Record<string, ColorToken>;
  };
  dimension: Record<string, DimensionToken>;
  duration: Record<string, DurationToken>;
  cubicBezier: Record<string, CubicBezierToken>;
  angle: Record<string, AngleToken>;
  number: Record<string, NumberToken>;
  shadow: Record<string, ShadowToken>;
  fontFamily: Record<string, FontFamilyToken>;
}

export function cubicBezierValue(v: [number, number, number, number]): string {
  return `cubic-bezier(${v.join(",")})`;
}

/** Every token whose CSS value is the same in both themes, in tokens.css order after the
 * light colours: the layer and mascot colours, then the scalar groups. One list, so render()
 * and flatten() cannot disagree about which groups exist. */
function fixedTokens(t: Tokens): { name: string; value: string; description: string; type: string }[] {
  const out: { name: string; value: string; description: string; type: string }[] = [];
  const add = (group: Record<string, { $value: unknown; $description?: string }>, type: string, value: (v: any) => string) => {
    for (const [name, tok] of tokenEntries(group)) out.push({ name, value: value(tok.$value), description: tok.$description ?? "", type });
  };
  add(t.color.layer, "color", String);
  add(t.color.mascot, "color", String);
  add(t.dimension, "dimension", String);
  add(t.duration, "duration", String);
  add(t.cubicBezier, "cubicBezier", cubicBezierValue);
  add(t.angle, "angle", String);
  add(t.number, "number", String);
  add(t.shadow, "shadow", shadowValue);
  add(t.fontFamily, "fontFamily", fontFamilyValue);
  return out;
}

/** A token group (color.light, color.layer, ...) may carry its own "$description" alongside its
 * tokens (documenting the group, not a token). Entries, with those `$`-prefixed group keys left
 * out. */
export function tokenEntries<T>(group: Record<string, T>): [string, T][] {
  return Object.entries(group).filter(([k]) => !k.startsWith("$"));
}

/** An alias like "{color.light.ink}" resolves to the CSS custom property of its last segment
 * ("--ink"), never to the literal colour: a shadow that names ink must track ink through both
 * themes, not freeze at whichever value it had when tokens.json was read. */
export function resolveAlias(value: string): string {
  const m = value.match(/^\{([^}]+)\}$/);
  if (!m) return value;
  const segs = m[1].split(".");
  return `var(--${segs[segs.length - 1]})`;
}

// CSS generic font keywords are never quoted; every other family name is, even a one-word one
// (matching ui.rs's original literal: ui-rounded and system-ui bare, "Nunito" quoted).
const GENERIC_FONT_KEYWORDS = new Set(["ui-rounded", "ui-monospace", "system-ui", "sans-serif", "serif", "monospace", "cursive", "fantasy"]);

export function fontFamilyValue(families: string[]): string {
  return families.map((f) => (GENERIC_FONT_KEYWORDS.has(f) ? f : `"${f}"`)).join(",");
}

export function shadowValue(s: ShadowToken["$value"]): string {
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
      name,
      cssVar: name,
      light: tok.$value,
      dark: d ? d.$value : tok.$value,
      description: tok.$description ?? "",
      type: "color",
    });
  }
  for (const f of fixedTokens(t)) {
    out.push({ name: f.name, cssVar: f.name, light: f.value, dark: f.value, description: f.description, type: f.type });
  }
  return out;
}

/** Renders tokens.css: byte for byte what `bun design/gen-tokens.ts` writes, so the drift test
 * can call it directly instead of shelling back out to a separate process. */
export function render(t: Tokens): string {
  const root: string[] = [];
  for (const [name, tok] of tokenEntries(t.color.light)) root.push(`--${name}:${tok.$value}`);
  for (const f of fixedTokens(t)) root.push(`--${f.name}:${f.value}`);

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
