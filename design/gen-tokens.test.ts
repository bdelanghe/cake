// design/gen-tokens.test.ts: the drift gate for design/tokens.css: a test fails when tokens.css is
// not what the generator produces from tokens.json. Run with `bun test design/gen-tokens.test.ts`.
//
// It also holds every text colour pair to WCAG AA (TEXT_PAIRS in tokens-lib.ts), keeps cake parts
// away from state colours, and keeps raw colours inside tokens.json. It runs under bun, not
// `cargo test`: the `test` job in .github/workflows/check.yml (its design steps) sets up bun and
// runs it, and `just tokens-check` runs the same.
import { expect, test } from "bun:test";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { TOKENS_CSS, flatten, loadTokens, render } from "./gen-tokens.ts";
import { ASSETS_OUT, ASSETS_SRC, renderAll } from "./gen-assets.ts";
import { ASSETS, ASSETS_NOT_RENDERED, COLOR_GROUPS, TEXT_PAIRS, renderAsset, chipBackgrounds, colorIn, colorValue, contrastPairs, contrastRatio, tokenControls, tokenEntries } from "./tokens-lib.ts";

test("tokens.css on disk is exactly what tokens.json renders", () => {
  const disk = readFileSync(TOKENS_CSS, "utf8");
  const fresh = render(loadTokens());
  expect(disk).toBe(fresh);
});

const HEX = /^#[0-9a-f]{6}$/;
const colors = flatten(loadTokens()).filter((x) => x.type === "color");

test("every colour has a light and a dark value, and each is a paint in the palette", () => {
  const t = loadTokens();
  const paints = new Set(tokenEntries(t.color.palette).map(([, p]) => p.$value));
  for (const group of COLOR_GROUPS) {
    for (const [name, tok] of tokenEntries(t.color[group])) {
      for (const value of [tok.$value, tok.$extensions.cake.dark]) expect(value, name).toMatch(/^\{color\.[\w.-]+\}$/);
      expect(tok.$description, name).toBeTruthy();
    }
  }
  for (const x of colors) {
    for (const theme of ["light", "dark"] as const) {
      expect(x[theme], x.name).toMatch(HEX);
      expect(paints.has(x[theme]), x.name).toBe(true);
    }
  }
});

test("the palette holds each colour once, every paint is used, and none is written to tokens.css", () => {
  const t = loadTokens();
  const paints = tokenEntries(t.color.palette);
  for (const [name, p] of paints) {
    expect(name).toMatch(/^[a-z]+(-[a-z]+)*$/);
    expect(p.$value, name).toMatch(HEX);
  }
  expect(new Set(paints.map(([, p]) => p.$value)).size).toBe(paints.length);
  const used = new Set(colors.flatMap((x) => [x.light, x.dark]));
  for (const [name, p] of paints) expect(used.has(p.$value), name).toBe(true);
  const written = new Set([...readFileSync(TOKENS_CSS, "utf8").matchAll(/--([\w-]+):/g)].map((m) => m[1]));
  for (const [name] of paints) if (!colors.some((x) => x.cssVar === name)) expect(written.has(name), name).toBe(false);
  // and a paint is no token: a template or a lookup cannot name one
  expect(() => colorIn(t, "light", "plum")).toThrow();
});

test("an alias that names nothing, or goes round in a circle, fails", () => {
  const t = loadTokens();
  expect(() => colorValue(t, "{color.palette.no-such-paint}", "light")).toThrow();
  expect(() => colorValue(t, "{color.palette.constructor}", "light")).toThrow();
  expect(() => colorValue(t, "#ff0000", "light")).toThrow();
  t.color.text.ink.$value = "{color.text.muted}";
  t.color.text.muted.$value = "{color.text.ink}";
  expect(() => colorValue(t, "{color.text.ink}", "light")).toThrow("circle");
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

test("every mascot colour is an m- name, the same in both themes", () => {
  for (const x of colors.filter((c) => c.group === "mascot")) {
    expect(x.name.startsWith("m-")).toBe(true);
    expect(x.dark, x.name).toBe(x.light);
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
// on-layer in both themes, and the halo ring is always drawn right against it, so the outline must
// hold 3 to 1 against the halo; then it stands out from a surface either by itself or through the
// ring (the halo against the surface). The surfaces are the page, the card, and the ink of the
// current baker's door, which a baker face sits on.
const NON_TEXT = 3;

test("every drawing's outline stands out from the page and the card, light and dark", () => {
  const t = loadTokens();
  const fails: string[] = [];
  for (const theme of ["light", "dark"] as const) {
    const ink = colorIn(t, theme, "on-layer");
    const halo = colorIn(t, theme, "halo");
    const ring = contrastRatio(ink, halo);
    if (ring < NON_TEXT) fails.push(`${theme} outline on its own halo: ${ring.toFixed(2)}`);
    for (const surface of ["page", "icing", "ink"]) {
      const bg = colorIn(t, theme, surface);
      const alone = contrastRatio(ink, bg);
      const through = contrastRatio(halo, bg);
      if (Math.max(alone, through) < NON_TEXT)
        fails.push(`${theme} outline on ${surface}: ${alone.toFixed(2)} alone, halo ${through.toFixed(2)} against it`);
    }
  }
  expect(fails).toEqual([]);
});

test("ui.css puts the halo on a baker's face and a cake maker, and on nothing that has its own rim", () => {
  const css = readFileSync(new URL("../crates/cake/src/ui.css", import.meta.url), "utf8");
  const rule = css.split("\n").find((l) => l.includes("drop-shadow(var(--halo-w) 0 0 var(--halo))")) ?? "";
  // a ring with no blur: a blur fades the glow into the card, so its edge would not hold 3:1.
  // Every shadow of the rule is `x y 0 colour`: its third length is a plain 0
  const shadows = [...rule.matchAll(/drop-shadow\(([^()]*(?:\([^()]*\))?[^()]*?) var\(--halo\)\)/g)].map((m) => m[1].trim().split(/\s+(?![^(]*\))/));
  expect(shadows.length).toBe(4);
  for (const s of shadows) expect(s[2]).toBe("0");
  const selector = rule.slice(0, rule.indexOf("{"));
  expect(selector.split(",").sort()).toEqual([".baker-art", ".cake-maker-art"]);
});

test("the halo is the page colour in light mode, so it does not show on the page", () => {
  const t = loadTokens();
  expect(colorIn(t, "light", "halo")).toBe(colorIn(t, "light", "page"));
});

test("every token ui.css sets text colour from is in the checked pairs", () => {
  const css = readFileSync(new URL("../crates/cake/src/ui.css", import.meta.url), "utf8");
  const used = new Set([...css.matchAll(/(?<![-\w])color:var\(--([\w-]+)\)/g)].map((m) => m[1]));
  const checked = new Set([...TEXT_PAIRS.map(([fg]) => fg), "on-layer"]);
  expect([...used].filter((name) => !checked.has(name))).toEqual([]);
});

// Storybook's Tokens page shows contrastPairs: exactly the pairs the AA tests here hold, no more
// and no fewer, so the page never shows a ratio nothing checks or leaves out one that is checked.
test("the pairs Storybook's Tokens page shows are the pairs held to AA here", () => {
  const t = loadTokens();
  const shown = contrastPairs(t).map(([fg, bg]) => `${fg} on ${bg}`);
  const held = [
    ...TEXT_PAIRS.map(([fg, bg]) => `${fg} on ${bg}`),
    ...[...chipBackgrounds(t), ...tokenEntries(t.color.cake).map(([n]) => n), ...tokenEntries(t.color.shop).map(([n]) => n)].map((bg) => `on-layer on ${bg}`),
    "page-line on page",
  ];
  expect([...shown].sort()).toEqual([...held].sort());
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

// The drawn cakes and the shop front (color.cake, color.shop): carried from #180 onto this layout.

const fixedColours = (t: ReturnType<typeof loadTokens>, group: "cake" | "shop" | "state") =>
  flatten(t).filter((x) => x.group === group).map((x) => ({ name: x.name, hex: x.light }));
/** The colours that mean a state of a slice: color.state. */
const states = (t: ReturnType<typeof loadTokens>) => fixedColours(t, "state");

test("the drawn groups are the same in both themes: only words, surfaces and rings change", () => {
  for (const x of colors.filter((c) => c.group !== "text" && c.group !== "surface")) expect(x.dark, x.name).toBe(x.light);
});

test("every cake part and shop colour carries its on-layer outline and face at AA, and a page line shows on the page, both themes", () => {
  const t = loadTokens();
  const fails: string[] = [];
  for (const theme of ["light", "dark"] as const) {
    for (const c of [...fixedColours(t, "cake"), ...fixedColours(t, "shop")]) {
      const r = contrastRatio(colorIn(t, theme, "on-layer"), c.hex);
      if (r < AA) fails.push(`${theme} on-layer on ${c.name}: ${r.toFixed(2)}`);
    }
    const r = contrastRatio(colorIn(t, theme, "page-line"), colorIn(t, theme, "page"));
    if (r < AA) fails.push(`${theme} page-line on page: ${r.toFixed(2)}`);
  }
  expect(fails).toEqual([]);
});

// art.rs rims the candles and the plates in cream, and their ink is dark on both pages.
test("a cream rim shows on the dark page", () => {
  const t = loadTokens();
  expect(contrastRatio(colorIn(t, "dark", "cream"), colorIn(t, "dark", "page"))).toBeGreaterThanOrEqual(AA);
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

// The sign's lettering keeps the colours it was drawn with, which are two states' colours.
const SIGN = ["sign-board", "sign-icing"];

test("no part of a cake is a state's colour, and a sponge, the biggest part, is well away from one", () => {
  const t = loadTokens();
  const fails: string[] = [];
  for (const x of fixedColours(t, "cake").filter((c) => !SIGN.includes(c.name))) {
    const least = x.name.startsWith("sponge-") ? 0.08 : 0.03;
    for (const s of states(t)) {
      const d = distance(x.hex, s.hex);
      if (d < least) fails.push(`${x.name} and ${s.name}: ${d.toFixed(3)}`);
    }
  }
  expect(fails).toEqual([]);
});

test("a filling shows between sponges, and a sprinkle shows on every frosting", () => {
  const cake = fixedColours(loadTokens(), "cake");
  const part = (prefix: string) => cake.filter((c) => c.name.startsWith(prefix));
  const fails: string[] = [];
  for (const f of part("filling-").filter((c) => c.name !== "filling-cream")) {
    for (const s of part("sponge-")) if (distance(f.hex, s.hex) <= 0.1) fails.push(`${f.name}, ${s.name}`);
  }
  for (const s of part("sprinkle-")) {
    for (const f of part("frosting-")) if (distance(s.hex, f.hex) <= 0.1) fails.push(`${s.name}, ${f.name}`);
  }
  expect(fails).toEqual([]);
});

const repo = join(dirname(TOKENS_CSS), "..");
const source = (path: string) => readFileSync(join(repo, path), "utf8");
const UI = ["ui.css", "ui.rs", "ui/art.rs", "parts.rs", "mascots.rs"].map((f) => `crates/cake/src/${f}`);
const STORYBOOK = [...new Bun.Glob("design/storybook/{stories,.storybook}/**/*.{js,ts,css,html}").scanSync({ cwd: repo, dot: true })];
const RAW = /#[0-9a-fA-F]{6}\b|#[0-9a-fA-F]{3}\b(?=["';\s])|\b(?:rgb|hsl|oklch|oklab)a?\(/g;

// check-literals.sh holds ui.css and art.rs; this also holds the other page sources, the mascots and Storybook.
test("no raw colour outside tokens.json", () => {
  expect(STORYBOOK.length).toBeGreaterThan(0);
  for (const path of [...UI, ...STORYBOOK]) expect(source(path).match(RAW) ?? [], path).toEqual([]);
});

test("every colour the pages and drawings name is a token", () => {
  // a token that is no custom property (the art colours) is not one a page or a drawing in code may name
  const known = new Set(flatten(loadTokens()).filter((x) => x.inCss !== false).map((x) => x.cssVar));
  // Set by a rule or a style attribute, which may be in another of these files than its use.
  const local = new Set(UI.flatMap((p) => [...source(p).matchAll(/--([\w-]+):/g)].map((m) => m[1])));
  const fails: string[] = [];
  for (const path of UI) {
    for (const [, name] of source(path).matchAll(/var\(--([\w-]+)(?=[,)])/g)) {
      if (!known.has(name) && !local.has(name)) fails.push(`${path}: --${name}`);
    }
  }
  expect(fails).toEqual([]);
});

test("a drawing names cake parts, never a state", () => {
  const drawn = source("crates/cake/src/ui/art.rs").split("mod tests")[0];
  for (const { name } of states(loadTokens())) expect(drawn.includes(`var(--${name})`), name).toBe(false);
});

test("tap targets and text never shrink past what people need", () => {
  const byName = Object.fromEntries(tokenControls(loadTokens()).map((c) => [c.name, c]));
  expect(byName.tap.range!.min).toBe(byName.tap.value);
  for (const n of ["text-s", "text-m", "text-l", "text-xl"]) expect(byName[n].range!.min).toBeGreaterThanOrEqual(0.75);
  // a share of the screen never goes past the whole screen, and its slider can be walked with the arrow keys
  const shares = Object.values(byName).filter((c) => c.unit === "svh" || c.unit === "vw");
  expect(shares.length).toBeGreaterThan(0);
  for (const c of shares) {
    expect(c.range!.max).toBeLessThanOrEqual(100);
    expect(c.range!.step).toBe(1);
    expect((c.range!.max - c.range!.min) / c.range!.step).toBeLessThanOrEqual(100);
  }
});

test("the mark, the wordmarks and the sticker art on disk are exactly what their templates and tokens.json render", () => {
  for (const { out, text } of renderAll()) expect(readFileSync(out, "utf8")).toBe(text);
});

test("the art colours are tokens for the drawn files only: none is a custom property in tokens.css", () => {
  const css = render(loadTokens());
  for (const name of Object.keys(loadTokens().color.art)) if (!name.startsWith("$")) expect(css).not.toContain(`--${name}:`);
  // and the colours the pages do read are all still there
  expect(css).toContain("--mark-ray-coral:");
});

test("every drawn .svg in assets/ is rendered from a template, or listed with why not", () => {
  const rendered = new Set(ASSETS.map((a) => a.out));
  const drawn = readdirSync(ASSETS_OUT).filter((f) => f.endsWith(".svg"));
  expect(drawn.filter((f) => !rendered.has(f) && !Object.hasOwn(ASSETS_NOT_RENDERED, f))).toEqual([]);
  // nothing is both rendered and excused, and nothing excused has gone away
  for (const f of Object.keys(ASSETS_NOT_RENDERED)) { expect(rendered.has(f)).toBe(false); expect(drawn).toContain(f); }
});

test("every art colour is used by a template", () => {
  const all = [...new Set(ASSETS.map((a) => a.template))].map((name) => readFileSync(join(ASSETS_SRC, name), "utf8")).join("\n");
  for (const name of Object.keys(loadTokens().color.art)) if (!name.startsWith("$")) expect(all).toContain(`{{${name}}}`);
});

test("every art colour is an art- name, on a paint no other token already holds", () => {
  const taken = new Set(colors.filter((c) => c.group !== "art").flatMap((c) => [c.light, c.dark]));
  for (const x of colors.filter((c) => c.group === "art")) {
    expect(x.name.startsWith("art-")).toBe(true);
    expect(x.dark, x.name).toBe(x.light);
    // an art shade that equals an existing token is that token: the template names it instead
    expect(taken.has(x.light), x.name).toBe(false);
  }
});

test("a brand template holds no colour of its own: every colour is a token", () => {
  for (const name of new Set(ASSETS.map((a) => a.template))) {
    const src = readFileSync(join(ASSETS_SRC, name), "utf8");
    expect(src).not.toMatch(/#[0-9a-fA-F]{6}\b/);
    expect(src).toMatch(/\{\{[\w-]+\}\}/);
  }
  expect(() => renderAsset(loadTokens(), '<path fill="#ff0000"/>', "light")).toThrow();
  for (const bad of [`<path fill='#ff0000'/>`, '<path fill = "#ffff"/>', '<path stroke="red"/>', '<stop style="stop-color: rgb(1,2,3)"/>',
    '<path fill="{{no-such-token}}"/>', '<path fill="{{constructor}}"/>', '<path fill="{{ ink }}"/>'])
    expect(() => renderAsset(loadTokens(), bad, "light")).toThrow();
  expect(renderAsset(loadTokens(), '<use href="#bad" fill="url(#base)" stroke="{{ink}}"/>', "light")).toContain('stroke="#');
});
