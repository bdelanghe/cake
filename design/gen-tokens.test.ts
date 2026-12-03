// design/gen-tokens.test.ts: the drift gate for design/tokens.css: a test fails when tokens.css is
// not what the generator produces from tokens.json. Run with `bun test design/gen-tokens.test.ts`.
//
// This lives OUTSIDE `cargo test --workspace`: the self-hosted CI runner for that command
// installs only rustup (see .github/workflows/check.yml), no bun or node, so a Rust test that
// shells out to either would either fail every CI run or have to silently skip — and a test that
// can skip can never fail, which defeats the point. `just tokens-check` runs it, and `just design`
// runs that before it builds Storybook, so whoever runs the design build still gets the gate.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { TOKENS_CSS, loadTokens, render } from "./gen-tokens.ts";
import { COLOR_GROUPS, colorValue, contrast, flatten, partner, tokenEntries } from "./tokens-lib.ts";

/** Raw colours written in mascots.rs when this was counted. */
const MASCOT_RAW = 59;

test("tokens.css on disk is exactly what tokens.json renders", () => {
  const disk = readFileSync(TOKENS_CSS, "utf8");
  const fresh = render(loadTokens());
  expect(disk).toBe(fresh);
});

const HEX = /^#[0-9a-f]{6}$/;
const colors = flatten(loadTokens()).filter((x) => x.type === "color");
const named = Object.fromEntries(colors.map((x) => [x.name, x]));

test("every colour has a light and a dark value, and each is a paint in the palette", () => {
  const t = loadTokens();
  const paints = new Set(tokenEntries(t.color.palette).map(([, p]) => p.$value));
  for (const group of COLOR_GROUPS) {
    for (const [name, tok] of tokenEntries(t.color[group])) {
      for (const value of [tok.$value, tok.$extensions.cake.dark]) {
        expect(value, name).toMatch(/^\{color\.[\w.-]+\}$/);
      }
      expect(tok.$description, name).toBeTruthy();
    }
  }
  for (const x of colors) {
    for (const theme of ["light", "dark"] as const) {
      expect(x[theme], x.name).toMatch(HEX);
      expect(paints.has(x[theme]), x.name).toBe(true);
    }
  }
  expect(new Set(colors.map((x) => x.name)).size).toBe(colors.length);
});

test("every paint in the palette is used, and none is written to tokens.css", () => {
  const t = loadTokens();
  const used = new Set(colors.flatMap((x) => [x.light, x.dark]));
  for (const [name, p] of tokenEntries(t.color.palette)) {
    expect(used.has(p.$value), name).toBe(true);
  }
  const written = new Set([...readFileSync(TOKENS_CSS, "utf8").matchAll(/--([\w-]+):/g)].map((m) => m[1]));
  const known = new Set(flatten(t).map((x) => x.cssVar));
  for (const name of written) expect(known.has(name), name).toBe(true);
});

test("an alias that names nothing, or goes round in a circle, fails", () => {
  const t = loadTokens();
  expect(() => colorValue(t, "{color.palette.no-such-paint}", "light")).toThrow();
  expect(() => colorValue(t, "#ff0000", "light")).toThrow();
  t.color.text.ink.$value = "{color.text.muted}";
  t.color.text.muted.$value = "{color.text.ink}";
  expect(() => colorValue(t, "{color.text.ink}", "light")).toThrow("circle");
});

// WCAG AA for text (4.5), used for drawn parts too: their outline and face are ink drawn on them.
test("every colour keeps a contrast of 4.5 with what it is read against, in both themes", () => {
  for (const x of colors) {
    const p = named[partner(x)];
    for (const theme of ["light", "dark"] as const) {
      expect(contrast(x[theme], p[theme]), `${x.name} on ${p.name}, ${theme}`).toBeGreaterThanOrEqual(4.5);
    }
  }
  // Words are also read on a card.
  for (const x of colors.filter((c) => c.group === "text" && c.name !== "on-layer")) {
    for (const theme of ["light", "dark"] as const) {
      expect(contrast(x[theme], named.icing[theme]), `${x.name} on icing, ${theme}`).toBeGreaterThanOrEqual(4.5);
    }
  }
});

/** How far apart two colours look: straight-line distance in OKLab. */
function distance(a: string, b: string): number {
  const lab = (hex: string) => {
    const [r, g, bl] = [1, 3, 5].map((i) => {
      const c = parseInt(hex.slice(i, i + 2), 16) / 255;
      return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    });
    const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * bl);
    const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * bl);
    const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * bl);
    return [
      0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
      1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
      0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    ];
  };
  const [p, q] = [lab(a), lab(b)];
  return Math.hypot(...p.map((v, i) => v - q[i]));
}

// art.rs rims the candles and the plates in cream, and their ink is dark on both pages.
test("a cream rim shows on the dark page", () => {
  expect(contrast(named.cream.dark, named.page.dark)).toBeGreaterThanOrEqual(4.5);
});

// The sign's lettering keeps the colours it was drawn with, which are two states' paints.
const SIGN = ["sign-board", "sign-icing"];

test("no part of a cake is a state's colour, and a sponge, the biggest part, is well away from one", () => {
  for (const x of colors.filter((c) => c.group === "cake" && !SIGN.includes(c.name))) {
    const least = x.name.startsWith("sponge-") ? 0.08 : 0.03;
    for (const s of colors.filter((c) => c.group === "state")) {
      expect(distance(x.light, s.light), `${x.name} and ${s.name}`).toBeGreaterThanOrEqual(least);
    }
  }
});

test("a filling shows between sponges, and a sprinkle shows on every frosting", () => {
  const part = (prefix: string) => colors.filter((c) => c.name.startsWith(prefix));
  for (const f of part("filling-").filter((c) => c.name !== "filling-cream")) {
    for (const s of part("sponge-")) expect(distance(f.light, s.light), `${f.name}, ${s.name}`).toBeGreaterThan(0.1);
  }
  for (const s of part("sprinkle-")) {
    for (const f of part("frosting-")) expect(distance(s.light, f.light), `${s.name}, ${f.name}`).toBeGreaterThan(0.1);
  }
});

const repo = join(dirname(TOKENS_CSS), "..");
const source = (path: string) => readFileSync(join(repo, path), "utf8");
const UI = ["ui.css", "ui.rs", "ui/art.rs", "parts.rs"].map((f) => `crates/cake/src/${f}`);
const STORYBOOK = [...new Bun.Glob("design/storybook/{stories,.storybook}/**/*.{js,ts,css,html}").scanSync({ cwd: repo, dot: true })];
const RAW = /#[0-9a-fA-F]{6}\b|#[0-9a-fA-F]{3}\b(?=["';\s])|\b(?:rgb|hsl|oklch|oklab)a?\(/g;

test("no raw colour outside tokens.json", () => {
  expect(STORYBOOK.length).toBeGreaterThan(0);
  for (const path of [...UI, ...STORYBOOK]) expect(source(path).match(RAW) ?? [], path).toEqual([]);
});

// mascots.rs draws pictures for a PR's page, where there is no stylesheet to name a token in. It
// holds its own colours; this number may go down and never up. Not looked at: assets/ (the brand
// drawings, which are files on their own) and test fixtures.
test("the mascots take no new raw colour", () => {
  expect((source("crates/cake/src/mascots.rs").match(RAW) ?? []).length).toBeLessThanOrEqual(MASCOT_RAW);
});

test("every colour the pages and drawings name is a token", () => {
  const known = new Set(flatten(loadTokens()).map((x) => x.cssVar));
  const paths = [...UI, "crates/cake/src/mascots.rs"];
  // Set by a rule or a style attribute, which may be in another of these files than its use.
  const local = new Set(paths.flatMap((p) => [...source(p).matchAll(/--([\w-]+):/g)].map((m) => m[1])));
  for (const path of paths) {
    for (const [, name] of source(path).matchAll(/var\(--([\w-]+)(?=[,)])/g)) {
      expect(known.has(name) || local.has(name), `${path}: --${name}`).toBe(true);
    }
  }
});

test("a drawing names cake parts, never a state", () => {
  const states = colors.filter((c) => c.group === "state").map((c) => c.name);
  const drawn = source("crates/cake/src/ui/art.rs").split("mod tests")[0];
  for (const name of states) expect(drawn.includes(`var(--${name})`), name).toBe(false);
});

test("the shadow's color is an alias, not a literal hex, so it tracks ink in dark mode", () => {
  const t = loadTokens();
  expect(t.shadow.drop.$value.color).toMatch(/^\{.*\}$/);
});
