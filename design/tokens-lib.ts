// design/tokens-lib.ts: pure functions over a parsed Tokens object — no file I/O, no Node-only
// import (`node:fs`, `node:path`, ...). design/gen-tokens.ts (the CLI generator, run under bun or
// node) wraps this with file reading/writing; design/storybook's Tokens and Mark doc pages import
// this file directly in the browser bundle (Vite can bundle plain, I/O-free TypeScript for the
// browser; it cannot bundle `node:fs` for it — that split is the whole reason this file exists
// separately from gen-tokens.ts).

/** A paint: a literal colour. Only color.palette holds these. */
export type PaletteToken = { $value: string; $description?: string };
/** A colour with a meaning: an alias for the light theme, and one for the dark. */
export type ColorToken = {
  $value: string;
  $extensions: { cake: { dark: string } };
  $description?: string;
};
export type DimensionToken = { $type: "dimension"; $value: string; $description?: string };
export type FontFamilyToken = { $type: "fontFamily"; $value: string[]; $description?: string };
export type ShadowToken = {
  $type: "shadow";
  $value: { offsetX: string; offsetY: string; blur: string; spread: string; color: string };
  $description?: string;
};

/** The groups written to tokens.css, in the order they are written. The palette is not one. */
export const COLOR_GROUPS = ["text", "surface", "state", "cake"] as const;
export type ColorGroup = (typeof COLOR_GROUPS)[number];
export type Theme = "light" | "dark";

export interface Tokens {
  color: { palette: Record<string, PaletteToken> } & Record<ColorGroup, Record<string, ColorToken>>;
  dimension: Record<string, DimensionToken>;
  shadow: Record<string, ShadowToken>;
  fontFamily: Record<string, FontFamilyToken>;
}

/** A token group (color.text, color.state, ...) may carry its own "$description" alongside its
 * tokens (documenting the group, not a token). Entries, with those `$`-prefixed group keys left
 * out. */
export function tokenEntries<T>(group: Record<string, T>): [string, T][] {
  return Object.entries(group).filter(([k]) => !k.startsWith("$"));
}

/** An alias like "{color.text.ink}" resolves to the CSS custom property of its last segment
 * ("--ink"), never to the literal colour: a shadow that names ink must track ink through both
 * themes, not freeze at whichever value it had when tokens.json was read. */
export function resolveAlias(value: string): string {
  const m = value.match(/^\{([^}]+)\}$/);
  if (!m) return value;
  const segs = m[1].split(".");
  return `var(--${segs[segs.length - 1]})`;
}

/** A colour alias followed to its paint, in one theme. Throws on an alias that names nothing, or
 * that goes round in a circle, so a misspelt token fails the generator instead of reaching a
 * page. */
export function colorValue(t: Tokens, alias: string, theme: Theme, seen: string[] = []): string {
  const m = alias.match(/^\{color\.([\w-]+)\.([\w-]+)\}$/);
  if (!m) throw new Error(`${alias}: a colour outside the palette must name another token`);
  if (seen.includes(alias)) throw new Error(`${[...seen, alias].join(" -> ")}: goes round in a circle`);
  const [, group, name] = m;
  if (group === "palette") {
    const paint = t.color.palette[name];
    if (!paint) throw new Error(`${alias}: no such paint`);
    return paint.$value;
  }
  const tok = COLOR_GROUPS.includes(group as ColorGroup) ? t.color[group as ColorGroup][name] : undefined;
  if (!tok) throw new Error(`${alias}: no such token`);
  return colorValue(t, theme === "dark" ? tok.$extensions.cake.dark : tok.$value, theme, [...seen, alias]);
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

/** One flat list of every token written to tokens.css: name, the CSS variable it generates, its
 * light and dark value (a colour's as the paint it names), its description, its $type, and for a
 * colour the group that says what it means. Storybook's Tokens table and the tests read this. */
export interface FlatToken {
  name: string;
  cssVar: string;
  light: string;
  dark: string;
  description: string;
  type: string;
  group?: ColorGroup;
}

export function flatten(t: Tokens): FlatToken[] {
  const out: FlatToken[] = [];
  for (const group of COLOR_GROUPS) {
    for (const [name, tok] of tokenEntries(t.color[group])) {
      out.push({
        name,
        cssVar: name,
        light: colorValue(t, tok.$value, "light"),
        dark: colorValue(t, tok.$extensions.cake.dark, "dark"),
        description: tok.$description ?? "",
        type: "color",
        group,
      });
    }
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

/** WCAG contrast between two #rrggbb colours: 1 (the same) to 21 (black on white). */
export function contrast(a: string, b: string): number {
  const lum = (hex: string) => {
    const [r, g, bl] = [1, 3, 5].map((i) => {
      const c = parseInt(hex.slice(i, i + 2), 16) / 255;
      return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * bl;
  };
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/** What a colour token is read against, so its contrast can be checked: words and the page's
 * lines against the page, the page and the card under ink, and every state and cake colour under
 * on-layer, the ink drawn on it. */
export function partner(t: FlatToken): string {
  if (t.name === "page" || t.name === "icing") return "ink";
  if (t.name === "on-layer") return "bad-chip";
  if (t.group === "text" || t.name === "page-line") return "page";
  return "on-layer";
}

/** Renders tokens.css: byte for byte what `bun design/gen-tokens.ts` writes, so the drift test
 * can call it directly instead of shelling back out to a separate process. */
export function render(t: Tokens): string {
  const flat = flatten(t);
  const root = flat.map((x) => `--${x.cssVar}:${x.light}`).join(";");
  const dark = flat
    .filter((x) => x.dark !== x.light)
    .map((x) => `--${x.cssVar}:${x.dark}`)
    .join(";");

  return (
    "/* GENERATED by design/gen-tokens.ts from design/tokens.json. Do not hand-edit: edit\n" +
    " * tokens.json and run `bun design/gen-tokens.ts` (or `node design/gen-tokens.ts`). */\n" +
    `:root{${root}}\n` +
    `@media (prefers-color-scheme:dark){:root:not([data-theme="light"]){${dark}}}\n` +
    `:root[data-theme="dark"]{${dark}}\n`
  );
}
