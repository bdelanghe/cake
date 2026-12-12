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

export type DurationToken = { $type: "duration"; $value: string; $description?: string };
export type CubicBezierToken = { $type: "cubicBezier"; $value: [number, number, number, number]; $description?: string };
/** Not a DTCG type (DTCG has no angle yet): cake's own, a CSS angle such as "6deg". */
export type AngleToken = { $type: "angle"; $value: string; $description?: string };
export type NumberToken = {
  $type: "number";
  $value: number;
  $description?: string;
  /** A Storybook control range, for the numbers the stylesheet reads live (not the drawing's build-time numbers). */
  $extensions?: { "place.cake.control"?: { min: number; max: number; step: number } };
};

/** The groups that give a colour a meaning, in tokens.css order. The palette is not one: its paints
 * are never written out, so nothing can use a paint directly. */
export const COLOR_GROUPS = ["text", "surface", "state", "cake", "shop", "mark", "mascot", "art"] as const;
export type ColorGroup = (typeof COLOR_GROUPS)[number];
export type Theme = "light" | "dark";

export interface Tokens {
  color: { palette: Record<string, PaletteToken> } & Record<ColorGroup, Record<string, ColorToken>>;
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

/** Every token that is not a colour, in tokens.css order after the colours: the scalar groups.
 * One list, so render() and flatten() cannot disagree about which groups exist. */
function scalarTokens(t: Tokens): { name: string; value: string; description: string; type: string }[] {
  const out: { name: string; value: string; description: string; type: string }[] = [];
  const add = (group: Record<string, { $value: unknown; $description?: string }>, type: string, value: (v: any) => string) => {
    for (const [name, tok] of tokenEntries(group)) out.push({ name, value: value(tok.$value), description: tok.$description ?? "", type });
  };
  add(t.dimension, "dimension", String);
  add(t.duration, "duration", String);
  add(t.cubicBezier, "cubicBezier", cubicBezierValue);
  add(t.angle, "angle", String);
  add(t.number, "number", String);
  add(t.shadow, "shadow", shadowValue);
  add(t.fontFamily, "fontFamily", fontFamilyValue);
  return out;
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
    const paint = Object.hasOwn(t.color.palette, name) ? t.color.palette[name] : undefined;
    if (!paint) throw new Error(`${alias}: no such paint`);
    return paint.$value;
  }
  const g = COLOR_GROUPS.includes(group as ColorGroup) ? t.color[group as ColorGroup] : undefined;
  const tok = g && Object.hasOwn(g, name) ? g[name] : undefined;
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

/** One flat list of every token: name, the CSS variable it generates, its light and dark value (a
 * colour's as the paint it names), its description, its $type, and for a colour the group that
 * says what it means. Storybook's Tokens table and the tests read this (the table's swatch is
 * decorative; the value is always shown as text too). */
export interface FlatToken {
  name: string;
  cssVar: string;
  light: string;
  dark: string;
  description: string;
  type: string;
  group?: ColorGroup;
  /** false for a token that is no custom property in tokens.css: the art colours, which only
   * the drawn files read. Absent means true. */
  inCss?: boolean;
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
        // the art colours are for the drawn files only (design/gen-assets.ts): they are tokens, and
        // they are not custom properties, so no page pays for them and no stylesheet rule can lean on one
        ...(group === "art" ? { inCss: false } : {}),
      });
    }
  }
  for (const f of scalarTokens(t)) {
    out.push({ name: f.name, cssVar: f.name, light: f.value, dark: f.value, description: f.description, type: f.type });
  }
  return out;
}

/** Renders tokens.css: byte for byte what `bun design/gen-tokens.ts` writes, so the drift test
 * can call it directly instead of shelling back out to a separate process. Only the colours with a
 * meaning are written, never the palette; the dark blocks hold the colours whose dark paint is not
 * their light one. */
export function render(t: Tokens): string {
  const flat = flatten(t).filter((x) => x.inCss !== false);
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

/** WCAG 2.x relative luminance of a six-digit hex colour. */
export function luminance(hex: string): number {
  if (!/^#[0-9a-fA-F]{6}$/.test(hex)) throw new Error(`not a six-digit hex colour: ${hex}`);
  const [r, g, b] = [1, 3, 5]
    .map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG 2.x contrast ratio between two hex colours, from 1 to 21. AA asks 4.5 for body text. */
export function contrastRatio(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/** The colour pairs cake draws text in: [text token, background token, where]. Both themes are
 * checked. gen-tokens.test.ts also fails if ui.css sets `color:` from a token missing here. */
export const TEXT_PAIRS: [string, string, string][] = [
  ["ink", "page", "body text"],
  ["ink", "icing", "text on a card"],
  ["muted", "page", "quiet text"],
  ["muted", "icing", "quiet text on a card"],
  ["bad", "page", "bad-news text"],
  ["bad", "icing", "bad-news text on a card"],
  ["ok", "page", "good-news text"],
  ["ok", "icing", "good-news text on a card"],
  ["loud", "page", "the loud line"],
  ["loud", "icing", "the loud line on a card"],
  ["page", "ink", "the current door in the nav, inverted"],
];

/** Every state colour a chip can be painted in carries --on-layer text, in both themes. */
export function chipBackgrounds(t: Tokens): string[] {
  return tokenEntries(t.color.state).map(([name]) => name);
}

/** A colour token's hex in one theme, by its name, from whichever group gives it its meaning: the
 * paint its alias names. A paint is not a token: naming one here throws, as does a name nothing
 * holds. */
export function colorIn(t: Tokens, theme: Theme, name: string): string {
  const group = COLOR_GROUPS.find((g) => Object.hasOwn(t.color[g], name) && !name.startsWith("$"));
  if (!group) throw new Error(`no colour token ${name}`);
  return colorValue(t, `{color.${group}.${name}}`, theme);
}

/** Every pair whose contrast cake depends on, as [foreground token, background token, where]: the
 * text pairs, on-layer on every chip, on-layer (the outline and face) on every cake part and shop
 * colour, and a page line on the page. Storybook's Tokens page shows each one's ratio, worked out
 * from the values, in both themes; gen-tokens.test.ts holds every one to WCAG AA. */
export function contrastPairs(t: Tokens): [string, string, string][] {
  const on = (group: Record<string, unknown>, where: string): [string, string, string][] =>
    tokenEntries(group).map(([name]) => ["on-layer", name, where]);
  return [
    ...TEXT_PAIRS,
    ...chipBackgrounds(t).map((bg): [string, string, string] => ["on-layer", bg, "a chip"]),
    ...on(t.color.cake, "a cake part"),
    ...on(t.color.shop, "the shop front"),
    ["page-line", "page", "a line on the page"],
  ];
}

/** One Storybook control: which token it sets, how, and over what range. */
export interface TokenControl {
  name: string;
  category: "motion" | "size" | "colour";
  description: string;
  value: number | string;
  unit: string;
  range?: { min: number; max: number; step: number };
  options?: string[];
}

/** The smallest a size control goes: half, except where that would fail people. A tap target
 * never shrinks below its token (44px, above WCAG 2.5.8's 24px), and text never below 0.75rem. */
function sizeFloor(name: string, v: number): number {
  if (name === "tap") return v;
  if (name.startsWith("text-")) return Math.min(v, Math.max(v / 2, 0.75));
  return v / 2;
}

/** A slider from about lo to about hi that lands on v exactly: Storybook's range snaps to min + k·step,
 * so both ends move inward to the nearest whole step from v (never past lo or hi). */
function onSteps(lo: number, v: number, hi: number, step: number): { min: number; max: number; step: number } {
  const r = (x: number) => Math.round(x * 1e6) / 1e6;
  return { min: r(v - step * Math.floor((v - lo) / step + 1e-9)), max: r(v + step * Math.floor((hi - v) / step + 1e-9)), step };
}

/** The knobs a story offers, all from tokens.json: the live numbers that declare a range (tempo,
 * sprinkle opacity), every tilt and turn from none to twice its value, every size from half to
 * twice (tap targets and text floored, see sizeFloor; a share of the screen never past the whole of it; the breakpoint excepted: @media cannot read a custom property), and every chip colour as
 * a choice among the chip colours, so no choice can break on-layer text contrast. */
export function tokenControls(t: Tokens): TokenControl[] {
  const out: TokenControl[] = [];
  for (const [name, tok] of tokenEntries(t.number)) {
    const range = tok.$extensions?.["place.cake.control"];
    if (range) out.push({ name, category: "motion", description: tok.$description ?? "", value: tok.$value, unit: "", range });
  }
  for (const [name, tok] of tokenEntries(t.angle)) {
    const v = parseFloat(tok.$value);
    out.push({ name, category: "motion", description: tok.$description ?? "", value: v, unit: "deg", range: onSteps(0, v, v * 2, v >= 20 ? 1 : 0.1) });
  }
  for (const [name, tok] of tokenEntries(t.dimension)) {
    if (name === "bp-wide") continue;
    const m = tok.$value.match(/^(-?[\d.]+)([a-z%]*)$/);
    if (!m) continue;
    const v = parseFloat(m[1]);
    // A share of the screen (svh, vw) moves a whole point at a time and never past the screen itself: above 100 a
    // height would make the page scroll. A size in the tens of rem moves a whole unit too; small ones keep the fine step.
    const screen = m[2] === "svh" || m[2] === "vw";
    const step = m[2] === "px" ? 0.5 : screen || v >= 20 ? 1 : 0.05;
    out.push({ name, category: "size", description: tok.$description ?? "", value: v, unit: m[2], range: onSteps(sizeFloor(name, v), v, screen ? Math.min(v * 2, 100) : v * 2, step) });
  }
  const chips = chipBackgrounds(t);
  const choices = [...new Set(chips.map((n) => colorIn(t, "light", n)))];
  for (const name of chips) {
    out.push({ name, category: "colour", description: t.color.state[name].$description ?? "", value: colorIn(t, "light", name), unit: "", options: choices });
  }
  return out;
}

/** The drawn brand files design/gen-assets.ts renders from design/assets-src/ into assets/: each
 * template with the theme it is rendered in. A light and a dark file share one template; only the
 * word itself ({{ink}}) differs between them. The sticker art (state marks, icons, mascot, tagline,
 * verbs) has one file each: its colours are fixed in both themes. */
export const ASSETS: { template: string; out: string; theme: "light" | "dark" }[] = [
  { template: "mark.svg", out: "mark.svg", theme: "light" },
  { template: "wordmark.svg", out: "wordmark.svg", theme: "light" },
  { template: "wordmark.svg", out: "wordmark-dark.svg", theme: "dark" },
  { template: "wordmark-shop.svg", out: "wordmark-shop.svg", theme: "light" },
  { template: "wordmark-shop.svg", out: "wordmark-shop-dark.svg", theme: "dark" },
  { template: "mark-sticker.svg", out: "mark-sticker.svg", theme: "light" },
  { template: "mark-iced.svg", out: "mark-iced.svg", theme: "light" },
  { template: "mark-pinned.svg", out: "mark-pinned.svg", theme: "light" },
  { template: "mark-fridge.svg", out: "mark-fridge.svg", theme: "light" },
  { template: "icon-slice.svg", out: "icon-slice.svg", theme: "light" },
  { template: "icon-branch.svg", out: "icon-branch.svg", theme: "light" },
  { template: "icon-check.svg", out: "icon-check.svg", theme: "light" },
  { template: "icon-lock.svg", out: "icon-lock.svg", theme: "light" },
  { template: "icon-snowflake.svg", out: "icon-snowflake.svg", theme: "light" },
  { template: "icon-oven.svg", out: "icon-oven.svg", theme: "light" },
  { template: "mascot.svg", out: "mascot.svg", theme: "light" },
  { template: "tagline.svg", out: "tagline.svg", theme: "light" },
  { template: "verb-show.svg", out: "verb-show.svg", theme: "light" },
  { template: "verb-move.svg", out: "verb-move.svg", theme: "light" },
  { template: "verb-ice.svg", out: "verb-ice.svg", theme: "light" },
  { template: "verb-bake.svg", out: "verb-bake.svg", theme: "light" },
  { template: "verb-serve-pr.svg", out: "verb-serve-pr.svg", theme: "light" },
  { template: "verb-fridge.svg", out: "verb-fridge.svg", theme: "light" },
];
/** The drawn files in assets/ that gen-assets.ts does not render, each with why. A test holds that
 * every other .svg there is in ASSETS, so a new drawing cannot arrive with colours of its own. */
export const ASSETS_NOT_RENDERED: Record<string, string> = {
  "mark-chocolate.svg": "written by assets/make-marks.ts: the mark's paths with a chocolate palette swapped in, not a template",
};

// a colour-valued attribute or CSS property, and the values it may hold in a template: a
// {{token}}, or a value that is no colour of its own
const COLOUR_PROP = /\b(fill|stroke|stop-color|flood-color|lighting-color|color)\s*(=\s*["']|:\s*)([^"';>]*)/g;
const NOT_A_COLOUR = /^(\{\{[\w-]+\}\}|none|url\(#[\w-]+\)|currentColor|inherit|transparent)$/;

/** One template with every {{token}} replaced by that colour token's hex in `theme`. A template
 * holds no colour of its own: any other colour value in it is an error, and so is a placeholder
 * left unfilled, so a colour cannot slip past the tokens. */
export function renderAsset(t: Tokens, template: string, theme: "light" | "dark"): string {
  const stray = [...template.matchAll(COLOUR_PROP)].map((m) => m[3].trim()).filter((v) => !NOT_A_COLOUR.test(v));
  if (stray.length) throw new Error(`a template holds a colour of its own: ${stray.join(" ")}`);
  const out = template.replace(/\{\{([\w-]+)\}\}/g, (_, name: string) => colorIn(t, theme, name));
  if (out.includes("{{")) throw new Error(`a placeholder is left unfilled: ${out.match(/\{\{[^}]*\}\}?/)![0]}`);
  return out;
}
