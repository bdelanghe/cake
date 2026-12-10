// design/gen-tokens.test.ts: the drift gate for design/tokens.css: a test fails when tokens.css is
// not what the generator produces from tokens.json. Run with `bun test design/gen-tokens.test.ts`.
//
// It also holds every text colour pair to WCAG AA (TEXT_PAIRS in tokens-lib.ts). It runs under bun, not
// `cargo test`: the first step of the `test` merge gate in .github/workflows/check.yml sets up bun and
// runs it, and `just tokens-check` runs the same.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { TOKENS_CSS, flatten, loadTokens, render } from "./gen-tokens.ts";
import { TEXT_PAIRS, chipBackgrounds, colorIn, contrastRatio, tokenControls } from "./tokens-lib.ts";

test("tokens.css on disk is exactly what tokens.json renders", () => {
  const disk = readFileSync(TOKENS_CSS, "utf8");
  const fresh = render(loadTokens());
  expect(disk).toBe(fresh);
});

test("every light color token has a dark override", () => {
  const t = loadTokens();
  for (const name of Object.keys(t.color.light)) {
    if (name.startsWith("$")) continue;
    expect(t.color.dark).toHaveProperty(name);
  }
});

test("the shadow's color is an alias, not a literal hex, so it tracks ink in dark mode", () => {
  const t = loadTokens();
  expect(t.shadow.drop.$value.color).toMatch(/^\{.*\}$/);
});

test("no two tokens render to the same CSS custom property", () => {
  const names = flatten(loadTokens()).map((x) => x.cssVar);
  expect(names.length).toBe(new Set(names).size);
});

test("motion tokens are well formed: durations in seconds, easings four numbers, angles in degrees", () => {
  const t = loadTokens();
  for (const [k, v] of Object.entries(t.duration)) if (!k.startsWith("$")) expect(v.$value).toMatch(/^\d*\.?\d+s$/);
  for (const [k, v] of Object.entries(t.cubicBezier)) if (!k.startsWith("$")) {
    expect(v.$value).toHaveLength(4);
    // x1 and x2 must lie in [0, 1] for a cubic-bezier() to be valid CSS
    expect(v.$value[0]).toBeGreaterThanOrEqual(0);
    expect(v.$value[0]).toBeLessThanOrEqual(1);
    expect(v.$value[2]).toBeGreaterThanOrEqual(0);
    expect(v.$value[2]).toBeLessThanOrEqual(1);
  }
  for (const [k, v] of Object.entries(t.angle)) if (!k.startsWith("$")) expect(v.$value).toMatch(/^\d*\.?\d+deg$/);
});

test("the mascot palette is only colours, every one a six-digit hex", () => {
  const t = loadTokens();
  for (const [k, v] of Object.entries(t.color.mascot)) if (!k.startsWith("$")) {
    expect(k.startsWith("m-")).toBe(true);
    expect(v.$value).toMatch(/^#[0-9a-f]{6}$/);
  }
});

// WCAG AA: 4.5 to 1 for text, checked for the strictest case (small text) in both themes.
const AA = 4.5;

test("every colour pair cake draws text in passes WCAG AA, light and dark", () => {
  const t = loadTokens();
  const fails: string[] = [];
  for (const theme of ["light", "dark"] as const) {
    for (const [fg, bg, where] of TEXT_PAIRS) {
      const r = contrastRatio(colorIn(t, theme, fg), colorIn(t, theme, bg));
      if (r < AA) fails.push(`${theme} ${fg} on ${bg} (${where}): ${r.toFixed(2)}`);
    }
    for (const bg of chipBackgrounds(t)) {
      const r = contrastRatio(colorIn(t, theme, "on-layer"), colorIn(t, theme, bg));
      if (r < AA) fails.push(`${theme} on-layer on ${bg} (a chip): ${r.toFixed(2)}`);
    }
  }
  expect(fails).toEqual([]);
});

// WCAG 1.4.11: 3 to 1 for the parts of a drawing that carry its shape. A drawing's outline is
// on-layer in both themes; it stands out from a surface either by itself, or through the halo
// glow around it (the outline against the halo, and the halo against the surface).
const NON_TEXT = 3;

test("every drawing's outline stands out from the page and the card, light and dark", () => {
  const t = loadTokens();
  const fails: string[] = [];
  for (const theme of ["light", "dark"] as const) {
    const ink = colorIn(t, theme, "on-layer");
    const halo = colorIn(t, theme, "halo");
    for (const surface of ["page", "icing"]) {
      const bg = colorIn(t, theme, surface);
      const alone = contrastRatio(ink, bg);
      const glowing = Math.min(contrastRatio(ink, halo), contrastRatio(halo, bg));
      if (Math.max(alone, glowing) < NON_TEXT)
        fails.push(`${theme} outline on ${surface}: ${alone.toFixed(2)} alone, ${glowing.toFixed(2)} through the halo`);
    }
  }
  expect(fails).toEqual([]);
});

test("ui.css puts the halo on every kind of drawing", () => {
  const css = readFileSync(new URL("../crates/cake/src/ui.css", import.meta.url), "utf8");
  const rule = css.split("\n").find((l) => l.includes("drop-shadow(var(--halo-w) 0 0 var(--halo))")) ?? "";
  // a ring with no blur: a blur fades the glow into the card, so its edge would not hold 3:1
  expect(rule).not.toMatch(/drop-shadow\([^)]*var\(--halo-w\) var\(--halo\)\)/);
  for (const art of [".cake-art", ".slice-art", ".baker-art", ".cake-maker-art"]) expect(rule).toContain(art);
});

test("every token ui.css sets text colour from is in the checked pairs", () => {
  const css = readFileSync(new URL("../crates/cake/src/ui.css", import.meta.url), "utf8");
  const used = new Set([...css.matchAll(/(?<![-\w])color:var\(--([\w-]+)\)/g)].map((m) => m[1]));
  const checked = new Set([...TEXT_PAIRS.map(([fg]) => fg), "on-layer"]);
  expect([...used].filter((name) => !checked.has(name))).toEqual([]);
});

test("the contrast function agrees with WCAG's own end points", () => {
  expect(contrastRatio("#000000", "#ffffff")).toBeCloseTo(21, 5);
  expect(contrastRatio("#777777", "#777777")).toBeCloseTo(1, 5);
  expect(contrastRatio("#767676", "#ffffff")).toBeGreaterThan(4.5);
});

test("every Storybook control starts at its token's value, inside its range", () => {
  const controls = tokenControls(loadTokens());
  expect(controls.length).toBeGreaterThan(20);
  for (const c of controls) {
    if (c.range) {
      expect(typeof c.value).toBe("number");
      expect(c.range.min).toBeLessThanOrEqual(c.value as number);
      expect(c.range.max).toBeGreaterThanOrEqual(c.value as number);
      // the slider lands on the token itself, so moving it away and back restores the exact value
      const k = ((c.value as number) - c.range.min) / c.range.step;
      expect(Math.abs(k - Math.round(k))).toBeLessThan(1e-6);
    } else {
      expect(c.options).toContain(c.value as string);
    }
  }
});

test("no control can break WCAG AA: every colour it offers carries on-layer text, both themes", () => {
  const t = loadTokens();
  const fails: string[] = [];
  for (const c of tokenControls(t).filter((c) => c.options)) {
    for (const option of c.options!) {
      for (const theme of ["light", "dark"] as const) {
        const r = contrastRatio(colorIn(t, theme, "on-layer"), option);
        if (r < AA) fails.push(`${c.name} = ${option}, ${theme}: ${r.toFixed(2)}`);
      }
    }
    // a free colour choice is only for chip colours, never for a colour a text pair names
    for (const [fg, bg] of TEXT_PAIRS) {
      if (fg === c.name || bg === c.name) fails.push(`${c.name} is a text pair colour and must not be a free choice`);
    }
  }
  expect(fails).toEqual([]);
});

test("tap targets and text never shrink past what people need", () => {
  const byName = Object.fromEntries(tokenControls(loadTokens()).map((c) => [c.name, c]));
  expect(byName.tap.range!.min).toBe(byName.tap.value);
  for (const n of ["text-s", "text-m", "text-l", "text-xl"]) expect(byName[n].range!.min).toBeGreaterThanOrEqual(0.75);
});
